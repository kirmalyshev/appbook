use crate::detect::detect;
use crate::spec::{
    countries, get, http_url, not_on_store, opt_string, slug, string_list, value_string, yaml_key,
    Spec,
};
use regex::Regex;
use serde_norway::{Mapping, Value};
use sha2::{Digest, Sha256};
use std::borrow::{Borrow, Cow};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;
use url::Url;

static SIZE_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-(?:390|1280|1440)$").unwrap());
static WIDTH_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-(\d+)\.[^.]+$").unwrap());
static HTTP_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://(www\.)?").unwrap());
static HTML_ENTITY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(?:#(\d+)|#[xX]([0-9a-fA-F]+)|(\w+));").unwrap());
static BOARD_HEAD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?is)<!--.*?-->|<style\b.*?</style\s*>|<script\b.*?</script\s*>|<title\b[^>]*>(.*?)</title\s*>|(<meta\b(?:"[^"]*"|'[^']*'|[^'">])*>)|<([a-z][\w-]*)"#,
    )
    .unwrap()
});
static META_NAME_ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\sname\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
});
static META_CONTENT_ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\scontent\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap()
});
static HTML_EXT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.html?$").unwrap());
static LEADING_NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+[-_]").unwrap());
static FLAT_GLOB_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\\/])\*\.(jpe?g|png|webp)$").unwrap());
static FLAT_EXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\.(jpe?g|png|webp)$").unwrap());
static HEX_COLOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#(?:[0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$").unwrap());
static CSS_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<link[^>]+href=["']?([^"'\s>?#]+\.css)"#).unwrap());
static DATA_L_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"data-l="([^"]+)""#).unwrap());

trait JoinSep: Iterator<Item = String> + Sized {
    fn join(self, sep: &str) -> String {
        self.collect::<Vec<_>>().join(sep)
    }
}
impl<I: Iterator<Item = String>> JoinSep for I {}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StoreMeta {
    pub id: String,
    pub name: String,
    pub seller: Option<String>,
    pub icon: Option<String>,
    pub url: Option<String>,
    pub price: Option<String>,
    pub rating: Option<f64>,
    pub ratings: Option<u64>,
    pub genre: Option<String>,
    pub description: Option<String>,
    pub kind: Option<String>,
    pub screenshots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_sold: Option<bool>,
}

impl StoreMeta {
    pub fn is_not_sold(&self) -> bool {
        self.not_sold.unwrap_or(false)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Review {
    pub rating: u8,
    pub title: String,
    pub body: String,
    pub date: String,
    pub version: String,
}

pub const BOARD_CAPTURE_GRACE_MS: u128 = 120_000;

fn metadata_mtime_ms(m: &fs::Metadata) -> u128 {
    m.modified()
        .ok()
        .and_then(|x| x.duration_since(UNIX_EPOCH).ok())
        .map(|x| x.as_millis())
        .unwrap_or(0)
}

pub fn file_mtime_ms(p: &Path) -> u128 {
    p.metadata().map(|m| metadata_mtime_ms(&m)).unwrap_or(0)
}

/// The files whose newest write decides whether a board capture is current: the board and the
/// stylesheets it links directly.
fn board_source_files_from_html(board: &Path, html: &str) -> Vec<PathBuf> {
    let mut deps = vec![board.to_path_buf()];
    for cap in CSS_LINK_RE.captures_iter(html) {
        deps.push(
            board
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(cap.get(1).unwrap().as_str()),
        );
    }
    deps
}

pub fn board_source_files(board: &Path) -> Vec<PathBuf> {
    board_source_files_from_html(board, &fs::read_to_string(board).unwrap_or_default())
}

/// Whether an existing capture is older than the newest board input. Generated captures use a
/// zero grace; a person's own captures use two minutes because one fresh checkout writes the
/// board and the capture together.
pub fn capture_is_older(board_ms: u128, capture_ms: u128, grace_ms: u128) -> bool {
    capture_ms != 0 && board_ms > capture_ms && board_ms - capture_ms >= grace_ms
}

#[derive(Clone, Debug)]
pub struct SitePage {
    pub rel: String,
    pub input_ms: u128,
}

#[derive(Default)]
pub struct SiteInventory {
    pub root: Option<PathBuf>,
    pub pages: Vec<SitePage>,
    pub problems: Vec<String>,
}

fn skipped_site_dir(name: &str, path: &Path, book: &Option<PathBuf>) -> bool {
    name.starts_with('.')
        || name == "node_modules"
        || book
            .as_ref()
            .is_some_and(|b| fs::canonicalize(path).ok().as_ref() == Some(b))
}

#[derive(Default)]
struct SiteWalk {
    html_files: Vec<PathBuf>,
    newest_other_ms: u128,
}

fn walk_site_tree(dir: &Path, book: &Option<PathBuf>, out: &mut SiteWalk) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if skipped_site_dir(&name, &path, book) {
                continue;
            }
            walk_site_tree(&path, book, out);
            continue;
        }
        if path
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| x.eq_ignore_ascii_case("html"))
            .unwrap_or(false)
        {
            out.html_files.push(path);
            continue;
        }
        let meta = if kind.is_symlink() {
            fs::metadata(&path).ok()
        } else {
            entry.metadata().ok()
        };
        if meta.as_ref().is_some_and(|x| x.is_file()) {
            out.newest_other_ms = out.newest_other_ms.max(file_mtime_ms(&path));
        }
    }
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|x| x.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn site_shot_stem(rel: &str) -> String {
    if let Some(prefix) = rel.strip_suffix("/index.html") {
        prefix.trim_matches('/').to_string()
    } else {
        rel.to_string()
    }
}

pub fn site_shot_path(out: &Path, rel: &str, w: u32) -> PathBuf {
    out.join("shots")
        .join("site")
        .join(format!("{}-{w}.jpg", site_shot_stem(rel)))
}

pub fn site_landing_inventory(landing: &Mapping, dir: &Path) -> SiteInventory {
    let mut out = SiteInventory::default();
    let Some(raw) = opt_string(landing.get(yaml_key("site"))) else {
        return out;
    };
    if raw.trim().is_empty() {
        out.problems
            .push("parts.landing.site: folder not found: (empty)".into());
        return out;
    }
    let root = dir.join(&raw);
    if !root.is_dir() {
        out.problems
            .push(format!("parts.landing.site: folder not found: {raw}"));
        return out;
    }
    let Ok(root) = fs::canonicalize(&root) else {
        out.problems
            .push(format!("parts.landing.site: folder cannot be read: {raw}"));
        return out;
    };
    let pages_value = landing.get(yaml_key("pages"));
    let requested = string_list(pages_value);
    let patterns = if !pages_value.is_some_and(|x| !x.is_null()) {
        vec!["*.html".to_string(), "**/*.html".to_string()]
    } else {
        requested
    };
    let book = fs::canonicalize(book_dir(dir)).ok();
    let mut walk = SiteWalk::default();
    walk_site_tree(&root, &book, &mut walk);
    let shared_ms = walk.newest_other_ms;
    let defaulted = !pages_value.is_some_and(|x| !x.is_null());
    let walked: Vec<(String, PathBuf)> = walk
        .html_files
        .iter()
        .filter_map(|f| {
            f.strip_prefix(&root)
                .ok()
                .map(|r| (slash_path(r), f.clone()))
        })
        .collect();
    for pattern in patterns {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        let bare = pattern
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        let bare = if bare.is_empty() {
            pattern.to_string()
        } else {
            bare
        };
        let Ok(glob) = glob::Pattern::new(&bare) else {
            out.problems
                .push(format!("parts.landing.pages: invalid pattern: {pattern}"));
            continue;
        };
        let mut eligible = 0;
        let options = glob::MatchOptions {
            require_literal_separator: true,
            ..glob::MatchOptions::new()
        };
        for (rel_walked, file) in &walked {
            if !glob.matches_with(rel_walked, options) {
                continue;
            }
            let Ok(canonical) = fs::canonicalize(file) else {
                continue;
            };
            let Ok(rel_path) = canonical.strip_prefix(&root) else {
                continue;
            };
            if rel_path.components().any(|c| {
                let name = c.as_os_str().to_string_lossy();
                name.starts_with('.') || name == "node_modules"
            }) || book.as_ref().is_some_and(|b| canonical.starts_with(b))
            {
                continue;
            }
            eligible += 1;
            let rel = slash_path(rel_path);
            if rel.is_empty() || out.pages.iter().any(|x| x.rel == rel) {
                continue;
            }
            out.pages.push(SitePage {
                input_ms: file_mtime_ms(&canonical).max(shared_ms),
                rel,
            });
        }
        if eligible == 0 && !defaulted {
            out.problems
                .push(format!("parts.landing.pages: no match: {pattern}"));
        }
    }
    out.pages.sort_by(|a, b| a.rel.cmp(&b.rel));
    if out.pages.is_empty() {
        out.problems
            .push(format!("parts.landing.pages: no matching page in {raw}"));
    }
    out.root = Some(root);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    pub section: String,
    pub file: PathBuf,
    pub href: String,
    pub shot: String,
    pub w: u32,
    pub h: u32,
    pub locale: Option<String>,
}

pub const PHONE_SIZE: (u32, u32) = (390, 844);
pub const WEB_SIZE: (u32, u32) = (1280, 800);

pub fn e(s: impl AsRef<str>) -> String {
    let s = s.as_ref();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&#38;"),
            '<' => out.push_str("&#60;"),
            '>' => out.push_str("&#62;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn book_dir(dir: &Path) -> PathBuf {
    dir.join("book")
}
pub fn store_dir(dir: &Path) -> PathBuf {
    dir.join("store")
}

fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn url(rel: &str) -> String {
    let u = rel
        .split(['/', '\\'])
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/");
    if u.starts_with('.') {
        u
    } else {
        format!("./{u}")
    }
}

fn href(r: &str) -> String {
    if http_url(r) {
        r.to_string()
    } else {
        url(r)
    }
}

fn canonicalish(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => canonicalish(parent).join(name),
        _ => path.to_path_buf(),
    }
}

fn relative_between(from: &Path, to: &Path) -> String {
    let a: Vec<_> = from.components().collect();
    let b: Vec<_> = to.components().collect();
    let mut i = 0;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    let mut parts: Vec<Cow<'_, str>> = Vec::with_capacity((a.len() - i) + (b.len() - i));
    for _ in i..a.len() {
        parts.push(Cow::Borrowed(".."));
    }
    for c in &b[i..] {
        if let Component::Normal(x) = c {
            parts.push(x.to_string_lossy());
        } else if i == 0 {
            parts.push(c.as_os_str().to_string_lossy());
        }
    }
    parts.join("/")
}

pub fn relative_path(from_dir: &Path, to: &Path) -> String {
    let from = canonicalish(from_dir);
    let to_c = canonicalish(to);
    relative_between(&from, &to_c)
}

/// Path parts inside the project as the language and folder rules see them. Leading parent
/// steps and spelling noise say nothing; the original index stays for removing a folder later.
fn visible_path_parts(path: &str) -> Vec<(usize, &str)> {
    path.split('/')
        .enumerate()
        .filter(|(_, part)| !matches!(*part, "" | "." | ".."))
        .collect()
}

#[derive(Clone)]
struct BesideHit {
    file: PathBuf,
    competitor: String,
    reference: bool,
}

type BesideMap = HashMap<String, Vec<BesideHit>>;

#[derive(Clone)]
struct DirEntryInfo {
    path: PathBuf,
    is_dir: bool,
    is_file: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BuildStats {
    canonicalized_dirs: usize,
    canonicalized_files: usize,
    canonicalized_symlinks: usize,
    symlink_checks: usize,
    dir_reads: usize,
    glob_runs: usize,
    meta_reads: usize,
    reviews_reads: usize,
    board_reads: usize,
    is_file_checks: usize,
}

/// Path key compared by exact spelling (`OsStr`) rather than normalized `Path` components,
/// so `"./a"`, `"a/"`, `"a//b"`, and `"boards/*/"` never alias `"a"`, `"a/b"`, or `"boards/*"`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ExactPath(OsString);

impl ExactPath {
    fn from_path(p: &Path) -> Self {
        Self(p.as_os_str().to_os_string())
    }
}

impl Borrow<OsStr> for ExactPath {
    fn borrow(&self) -> &OsStr {
        self.0.as_os_str()
    }
}

type PathList = Rc<Vec<PathBuf>>;
type StoreKey = (PathBuf, String, String);
type BoardSays = (Option<String>, Option<String>);
type UsedInMap = HashMap<String, Vec<(String, String)>>;
type BoardEntry = (Vec<String>, PathBuf, u32, Option<String>, String);
type CaptureMap = HashMap<Option<String>, HashMap<String, Vec<CaptureEntry>>>;
type CaptureRankKey = (
    usize,
    usize,
    Reverse<(Vec<bool>, Reverse<usize>)>,
    usize,
    usize,
);
type LocaleSpellings = Vec<(String, String)>;

#[derive(Clone, Copy)]
struct CaptureAge {
    board_ms: u128,
    capture_ms: u128,
}

fn last_part_has_wildcard(raw: &str) -> bool {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    last.chars().any(|c| matches!(c, '*' | '?' | '[' | ']'))
}

struct BuildCache {
    remember: bool,
    dir_cache: RefCell<HashMap<ExactPath, (PathBuf, bool)>>,
    path_cache: RefCell<HashMap<ExactPath, PathBuf>>,
    non_symlink_paths: RefCell<HashSet<ExactPath>>,
    disk_cased_paths: RefCell<HashSet<ExactPath>>,
    dir_entries: RefCell<HashMap<ExactPath, Option<Rc<Vec<DirEntryInfo>>>>>,
    tree_cache: RefCell<HashMap<(ExactPath, bool), PathList>>,
    images_cache: RefCell<HashMap<ExactPath, PathList>>,
    scan_raw_cache: RefCell<HashMap<(ExactPath, bool, bool), PathList>>,
    // Component equality is right for StoreKey: store_dir(dir)/<slug>/<cc>/{meta,reviews}.json
    // always ends in a fixed file name and caches parsed JSON (no paths or spelling-dependent output).
    meta_cache: RefCell<HashMap<StoreKey, Option<Rc<StoreMeta>>>>,
    reviews_cache: RefCell<HashMap<StoreKey, Option<Rc<Vec<Review>>>>>,
    board_says_cache: RefCell<HashMap<(ExactPath, String), BoardSays>>,
    locale_spellings_cache: RefCell<HashMap<Vec<String>, Rc<LocaleSpellings>>>,
    is_file_cache: RefCell<HashMap<ExactPath, bool>>,
    file_mtime_cache: RefCell<HashMap<ExactPath, u128>>,
    board_sources_cache: RefCell<HashMap<ExactPath, PathList>>,
    stale_marks: RefCell<HashSet<PathBuf>>,
    site_problems: RefCell<Vec<String>>,
    names_cache: RefCell<Option<Rc<Names>>>,
    beside_cache: RefCell<Option<Rc<BesideMap>>>,
    stats: RefCell<BuildStats>,
}

impl BuildCache {
    fn with_remember(remember: bool) -> Self {
        Self {
            remember,
            dir_cache: RefCell::new(HashMap::new()),
            path_cache: RefCell::new(HashMap::new()),
            non_symlink_paths: RefCell::new(HashSet::new()),
            disk_cased_paths: RefCell::new(HashSet::new()),
            dir_entries: RefCell::new(HashMap::new()),
            tree_cache: RefCell::new(HashMap::new()),
            images_cache: RefCell::new(HashMap::new()),
            scan_raw_cache: RefCell::new(HashMap::new()),
            meta_cache: RefCell::new(HashMap::new()),
            reviews_cache: RefCell::new(HashMap::new()),
            board_says_cache: RefCell::new(HashMap::new()),
            locale_spellings_cache: RefCell::new(HashMap::new()),
            is_file_cache: RefCell::new(HashMap::new()),
            file_mtime_cache: RefCell::new(HashMap::new()),
            board_sources_cache: RefCell::new(HashMap::new()),
            stale_marks: RefCell::new(HashSet::new()),
            site_problems: RefCell::new(Vec::new()),
            names_cache: RefCell::new(None),
            beside_cache: RefCell::new(None),
            stats: RefCell::new(BuildStats::default()),
        }
    }

    fn new() -> Self {
        Self::with_remember(true)
    }

    fn locale_spellings(&self, locales: &[String]) -> Rc<LocaleSpellings> {
        if let Some(hit) = self.locale_spellings_cache.borrow().get(locales) {
            return hit.clone();
        }
        let spellings = Rc::new(build_locale_spellings(locales));
        self.locale_spellings_cache
            .borrow_mut()
            .insert(locales.to_vec(), spellings.clone());
        spellings
    }

    #[cfg(test)]
    fn uncached() -> Self {
        Self::with_remember(false)
    }

    fn file_mtime_ms(&self, path: &Path) -> u128 {
        if self.remember {
            if let Some(hit) = self.file_mtime_cache.borrow().get(path.as_os_str()) {
                return *hit;
            }
        }
        let value = file_mtime_ms(path);
        if self.remember {
            self.file_mtime_cache
                .borrow_mut()
                .insert(ExactPath::from_path(path), value);
        }
        value
    }

    fn board_source_files(&self, board: &Path) -> PathList {
        if self.remember {
            if let Some(hit) = self.board_sources_cache.borrow().get(board.as_os_str()) {
                return hit.clone();
            }
        }
        let files = Rc::new(board_source_files(board));
        if self.remember {
            self.board_sources_cache
                .borrow_mut()
                .insert(ExactPath::from_path(board), files.clone());
        }
        files
    }

    fn capture_age(&self, board: &Path, capture: &Path, grace_ms: u128) -> Option<CaptureAge> {
        let capture_ms = self.file_mtime_ms(capture);
        if capture_ms == 0 {
            return None;
        }
        let board_ms = self
            .board_source_files(board)
            .iter()
            .map(|f| self.file_mtime_ms(f))
            .max()
            .unwrap_or(0);
        capture_is_older(board_ms, capture_ms, grace_ms).then_some(CaptureAge {
            board_ms,
            capture_ms,
        })
    }

    fn note_stale_mark(&self, capture: &Path) {
        self.stale_marks.borrow_mut().insert(capture.to_path_buf());
    }

    fn note_site_problems(&self, problems: &[String]) {
        let mut mine = self.site_problems.borrow_mut();
        for p in problems {
            if !mine.contains(p) {
                mine.push(p.clone());
            }
        }
    }

    fn stale_count(&self) -> usize {
        self.stale_marks.borrow().len()
    }

    fn canonicalish_dir(&self, path: &Path) -> (PathBuf, bool) {
        if !self.remember {
            return match path.canonicalize() {
                Ok(canon) => (canon, true),
                Err(_) => (canonicalish(path), false),
            };
        }
        if let Some(hit) = self.dir_cache.borrow().get(path.as_os_str()) {
            return hit.clone();
        }
        self.stats.borrow_mut().canonicalized_dirs += 1;
        let result = match path.canonicalize() {
            Ok(canon) => (canon, true),
            Err(_) => match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                    let (canon_parent, _) = self.canonicalish_dir(parent);
                    (canon_parent.join(name), false)
                }
                _ => (path.to_path_buf(), false),
            },
        };
        self.dir_cache
            .borrow_mut()
            .insert(ExactPath::from_path(path), result.clone());
        result
    }

    fn canonicalish_path(&self, path: &Path) -> PathBuf {
        if !self.remember {
            return canonicalish(path);
        }
        if let Some(hit) = self.path_cache.borrow().get(path.as_os_str()) {
            return hit.clone();
        }
        if let Some((hit, _)) = self.dir_cache.borrow().get(path.as_os_str()) {
            return hit.clone();
        }
        let resolved = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                let (canon_parent, parent_exists) = self.canonicalish_dir(parent);
                let candidate = canon_parent.join(name);
                if !parent_exists || self.non_symlink_paths.borrow().contains(path.as_os_str()) {
                    candidate
                } else if self.disk_cased_paths.borrow().contains(path.as_os_str()) {
                    self.stats.borrow_mut().symlink_checks += 1;
                    match fs::symlink_metadata(&candidate) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            self.stats.borrow_mut().canonicalized_symlinks += 1;
                            candidate.canonicalize().unwrap_or(candidate)
                        }
                        Ok(meta) => {
                            let ms = metadata_mtime_ms(&meta);
                            {
                                let mut times = self.file_mtime_cache.borrow_mut();
                                times.insert(ExactPath::from_path(path), ms);
                                times.insert(ExactPath::from_path(&candidate), ms);
                            }
                            candidate
                        }
                        _ => candidate,
                    }
                } else {
                    self.stats.borrow_mut().canonicalized_files += 1;
                    path.canonicalize().unwrap_or(candidate)
                }
            }
            _ => canonicalish(path),
        };
        self.path_cache
            .borrow_mut()
            .insert(ExactPath::from_path(path), resolved.clone());
        resolved
    }

    fn relative_path(&self, from_dir: &Path, to: &Path) -> String {
        if !self.remember {
            return relative_path(from_dir, to);
        }
        let (from, _) = self.canonicalish_dir(from_dir);
        let to_c = self.canonicalish_path(to);
        relative_between(&from, &to_c)
    }

    fn rel(&self, dir: &Path, file: &Path) -> String {
        self.relative_path(dir, file)
    }

    fn rel_media(&self, out: &Path, file: &Path) -> String {
        url(&self.relative_path(out, file))
    }

    fn read_dir_cached(&self, abs: &Path) -> Option<Rc<Vec<DirEntryInfo>>> {
        if self.remember {
            if let Some(hit) = self.dir_entries.borrow().get(abs.as_os_str()) {
                return hit.clone();
            }
        }
        self.stats.borrow_mut().dir_reads += 1;
        let rd = match fs::read_dir(abs) {
            Ok(rd) => rd,
            Err(_) => {
                if self.remember {
                    self.dir_entries
                        .borrow_mut()
                        .insert(ExactPath::from_path(abs), None);
                }
                return None;
            }
        };
        let mut raw_entries: Vec<_> = rd.flatten().collect();
        raw_entries.sort_by_key(|x| x.file_name());
        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut non_symlinks = self.non_symlink_paths.borrow_mut();
        for x in raw_entries {
            let p = x.path();
            let (is_dir, is_file) = match x.file_type() {
                Ok(ft) if ft.is_dir() => {
                    if self.remember {
                        non_symlinks.insert(ExactPath::from_path(&p));
                    }
                    (true, false)
                }
                Ok(ft) if ft.is_file() => {
                    if self.remember {
                        non_symlinks.insert(ExactPath::from_path(&p));
                    }
                    (false, true)
                }
                Ok(ft) if ft.is_symlink() => match p.metadata() {
                    Ok(m) => (m.is_dir(), m.is_file()),
                    Err(_) => (false, false),
                },
                _ => match p.metadata() {
                    Ok(m) => (m.is_dir(), m.is_file()),
                    Err(_) => (false, false),
                },
            };
            entries.push(DirEntryInfo {
                path: p,
                is_dir,
                is_file,
            });
        }
        drop(non_symlinks);
        let rc = Rc::new(entries);
        if self.remember {
            self.dir_entries
                .borrow_mut()
                .insert(ExactPath::from_path(abs), Some(rc.clone()));
        }
        Some(rc)
    }

    fn tree(&self, abs: &Path, images_only: bool) -> Rc<Vec<PathBuf>> {
        if !self.remember {
            return Rc::new(tree(abs, images_only));
        }
        let key = (ExactPath::from_path(abs), images_only);
        if let Some(hit) = self.tree_cache.borrow().get(&key) {
            return hit.clone();
        }
        let mut out = Vec::new();
        fn walk(ctx: &BuildCache, d: &Path, images_only: bool, out: &mut Vec<PathBuf>) {
            let Some(entries) = ctx.read_dir_cached(d) else {
                return;
            };
            for x in entries.iter() {
                if x.is_dir {
                    walk(ctx, &x.path, images_only, out);
                } else if !images_only || media_file(&x.path) {
                    out.push(x.path.clone());
                }
            }
        }
        walk(self, abs, images_only, &mut out);
        out.sort();
        let rc = Rc::new(out);
        self.tree_cache.borrow_mut().insert(key, rc.clone());
        rc
    }

    fn images(&self, abs: &Path) -> Rc<Vec<PathBuf>> {
        if !self.remember {
            let mut out: Vec<PathBuf> = if abs.is_dir() {
                fs::read_dir(abs)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|x| x.path())
                    .filter(|p| p.is_file() && image_file(p))
                    .collect()
            } else {
                vec![]
            };
            out.sort();
            return Rc::new(out);
        }
        if let Some(hit) = self.images_cache.borrow().get(abs.as_os_str()) {
            return hit.clone();
        }
        let mut out = Vec::new();
        if let Some(entries) = self.read_dir_cached(abs) {
            for x in entries.iter() {
                if x.is_file && image_file(&x.path) {
                    out.push(x.path.clone());
                }
            }
        }
        out.sort();
        let rc = Rc::new(out);
        self.images_cache
            .borrow_mut()
            .insert(ExactPath::from_path(abs), rc.clone());
        rc
    }

    fn scan_raw(&self, dir: &Path, raw: &str, images_only: bool) -> Rc<Vec<PathBuf>> {
        let abs = dir.join(raw);
        let plain = !raw
            .chars()
            .any(|c| matches!(c, '*' | '?' | '{' | '}' | '[' | ']'));
        let key = (ExactPath::from_path(&abs), plain, images_only);
        if self.remember {
            if let Some(hit) = self.scan_raw_cache.borrow().get(&key) {
                return hit.clone();
            }
        }
        let mut files = if plain && abs.is_dir() {
            (*self.tree(&abs, images_only)).clone()
        } else if plain && abs.exists() {
            vec![abs.clone()]
        } else {
            self.stats.borrow_mut().glob_runs += 1;
            let pat = abs.to_string_lossy().to_string();
            let glob_files: Vec<PathBuf> = glob::glob(&pat)
                .map(|xs| xs.flatten().collect())
                .unwrap_or_default();
            if self.remember && last_part_has_wildcard(raw) {
                let trimmed = raw.trim_end_matches(['/', '\\']);
                let last = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
                let starstar_root = (last == "**")
                    .then(|| abs.parent().map(Path::to_path_buf))
                    .flatten();
                let mut disk_cased = self.disk_cased_paths.borrow_mut();
                for f in &glob_files {
                    if starstar_root.as_deref() != Some(f.as_path()) {
                        disk_cased.insert(ExactPath::from_path(f));
                    }
                }
            }
            glob_files
        };
        if images_only {
            files.retain(|f| media_file(f));
        }
        let rc = Rc::new(files);
        if self.remember {
            self.scan_raw_cache.borrow_mut().insert(key, rc.clone());
        }
        rc
    }

    fn scan_files(&self, dir: &Path, input: Option<&Value>, images_only: bool) -> Vec<PathBuf> {
        if !self.remember {
            return scan_files(dir, input, images_only);
        }
        let mut out = Vec::<PathBuf>::new();
        for raw in listify(input) {
            if raw.trim().is_empty() || http_url(&raw) {
                continue;
            }
            out.extend(self.scan_raw(dir, &raw, images_only).iter().cloned());
        }
        out.sort();
        out.dedup();
        out
    }

    fn store_meta(&self, dir: &Path, name: &str, cc: &str) -> Option<Rc<StoreMeta>> {
        if !self.remember {
            return store_meta(dir, name, cc).map(Rc::new);
        }
        let key = (store_dir(dir), slug(name), cc.to_string());
        if let Some(hit) = self.meta_cache.borrow().get(&key) {
            return hit.clone();
        }
        self.stats.borrow_mut().meta_reads += 1;
        let path = key.0.join(&key.1).join(&key.2).join("meta.json");
        let parsed = fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<StoreMeta>(&s).ok())
            .map(Rc::new);
        self.meta_cache.borrow_mut().insert(key, parsed.clone());
        parsed
    }

    fn store_not_sold(&self, dir: &Path, name: &str, cc: &str) -> bool {
        self.store_meta(dir, name, cc)
            .map(|m| m.is_not_sold())
            .unwrap_or(false)
    }

    fn reviews(&self, dir: &Path, name: &str, cc: &str) -> Option<Rc<Vec<Review>>> {
        if !self.remember {
            return reviews(dir, name, cc).map(Rc::new);
        }
        let key = (store_dir(dir), slug(name), cc.to_string());
        if let Some(hit) = self.reviews_cache.borrow().get(&key) {
            return hit.clone();
        }
        self.stats.borrow_mut().reviews_reads += 1;
        let path = key.0.join(&key.1).join(&key.2).join("reviews.json");
        let parsed = fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<Review>>(&s).ok())
            .map(Rc::new);
        self.reviews_cache.borrow_mut().insert(key, parsed.clone());
        parsed
    }

    fn board_says(&self, file: &Path, app: &str) -> (Option<String>, Option<String>) {
        if !self.remember {
            return board_says(file, app);
        }
        let key = (ExactPath::from_path(file), app.to_string());
        if let Some(hit) = self.board_says_cache.borrow().get(&key) {
            return hit.clone();
        }
        self.stats.borrow_mut().board_reads += 1;
        let html = fs::read_to_string(file).unwrap_or_default();
        if !self
            .board_sources_cache
            .borrow()
            .contains_key(file.as_os_str())
        {
            self.board_sources_cache.borrow_mut().insert(
                ExactPath::from_path(file),
                Rc::new(board_source_files_from_html(file, &html)),
            );
        }
        let res = board_says_html(&html, app);
        self.board_says_cache.borrow_mut().insert(key, res.clone());
        res
    }

    fn is_file(&self, path: &Path) -> bool {
        if !self.remember {
            self.stats.borrow_mut().is_file_checks += 1;
            return path.is_file();
        }
        if let Some(&hit) = self.is_file_cache.borrow().get(path.as_os_str()) {
            return hit;
        }
        self.stats.borrow_mut().is_file_checks += 1;
        let val = path.is_file();
        self.is_file_cache
            .borrow_mut()
            .insert(ExactPath::from_path(path), val);
        val
    }

    fn names(&self, s: &Spec, dir: &Path) -> Rc<Names> {
        if !self.remember {
            return Names::new(self, s, dir);
        }
        if let Some(hit) = self.names_cache.borrow().as_ref() {
            return hit.clone();
        }
        let built = Names::new(self, s, dir);
        *self.names_cache.borrow_mut() = Some(built.clone());
        built
    }

    fn beside(&self, s: &Spec, dir: &Path) -> Rc<BesideMap> {
        if !self.remember {
            return Rc::new(beside_index(self, s, dir));
        }
        if let Some(hit) = self.beside_cache.borrow().as_ref() {
            return hit.clone();
        }
        let built = Rc::new(beside_index(self, s, dir));
        *self.beside_cache.borrow_mut() = Some(built.clone());
        built
    }
}

fn prop<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(Value::as_mapping)
        .and_then(|m| m.get(yaml_key(key)))
}

fn obj(v: Option<&Value>) -> Option<&Mapping> {
    v.and_then(Value::as_mapping)
}

fn part_obj<'a>(s: &'a Spec, key: &str) -> Option<&'a Mapping> {
    match get(s, &format!("parts.{key}")) {
        Some(Value::Mapping(m)) => Some(m),
        _ => None,
    }
}

/// A part's mapping where `true` stands for the empty object; `false` and absent stay
/// silent, every other shape is one named problem line.
fn part_shape(s: &Spec, key: &str, ctx: &BuildCache) -> Option<Mapping> {
    match get(s, &format!("parts.{key}")) {
        Some(Value::Mapping(m)) => Some(m.clone()),
        Some(Value::Bool(true)) => Some(Mapping::new()),
        Some(Value::Bool(false)) | Some(Value::Null) | None => None,
        Some(_) => {
            ctx.note_site_problems(&[format!("parts.{key}: not a mapping")]);
            None
        }
    }
}

fn listify(v: Option<&Value>) -> Vec<String> {
    string_list(v)
}

fn media_file(f: &Path) -> bool {
    f.extension()
        .and_then(|x| x.to_str())
        .map(|x| {
            matches!(
                x.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "svg" | "ico"
            )
        })
        .unwrap_or(false)
}

fn image_file(f: &Path) -> bool {
    f.extension()
        .and_then(|x| x.to_str())
        .map(|x| {
            matches!(
                x.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif"
            )
        })
        .unwrap_or(false)
}

fn html_file(f: &Path) -> bool {
    f.extension()
        .and_then(|x| x.to_str())
        .map(|x| matches!(x.to_ascii_lowercase().as_str(), "html" | "htm"))
        .unwrap_or(false)
}

pub fn tree(abs: &Path, images_only: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !abs.is_dir() {
        return out;
    }
    fn walk(d: &Path, images_only: bool, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = fs::read_dir(d).into_iter().flatten().flatten().collect();
        entries.sort_by_key(|x| x.file_name());
        for x in entries {
            let p = x.path();
            if p.is_dir() {
                walk(&p, images_only, out);
            } else if !images_only || media_file(&p) {
                out.push(p);
            }
        }
    }
    walk(abs, images_only, &mut out);
    out.sort();
    out
}

pub fn scan_files(dir: &Path, input: Option<&Value>, images_only: bool) -> Vec<PathBuf> {
    let mut out = Vec::<PathBuf>::new();
    for raw in listify(input) {
        if raw.trim().is_empty() || http_url(&raw) {
            continue;
        }
        let abs = dir.join(&raw);
        let plain = !raw
            .chars()
            .any(|c| matches!(c, '*' | '?' | '{' | '}' | '[' | ']'));
        let mut files = if plain && abs.is_dir() {
            tree(&abs, images_only)
        } else if plain && abs.exists() {
            vec![abs]
        } else {
            let pat = dir.join(&raw).to_string_lossy().to_string();
            glob::glob(&pat)
                .map(|xs| xs.flatten().collect())
                .unwrap_or_default()
        };
        if images_only {
            files.retain(|f| media_file(f));
        }
        out.extend(files);
    }
    out.sort();
    out.dedup();
    out
}

pub fn store_meta(dir: &Path, name: &str, cc: &str) -> Option<StoreMeta> {
    serde_json::from_str(
        &fs::read_to_string(store_dir(dir).join(slug(name)).join(cc).join("meta.json")).ok()?,
    )
    .ok()
}

pub fn store_not_sold(dir: &Path, name: &str, cc: &str) -> bool {
    store_meta(dir, name, cc)
        .map(|m| m.is_not_sold())
        .unwrap_or(false)
}

pub fn reviews(dir: &Path, name: &str, cc: &str) -> Option<Vec<Review>> {
    serde_json::from_str(
        &fs::read_to_string(
            store_dir(dir)
                .join(slug(name))
                .join(cc)
                .join("reviews.json"),
        )
        .ok()?,
    )
    .ok()
}

fn reference_capture_data(ctx: &BuildCache, dir: &Path, name: &str) -> bool {
    let folder = if slug(name).is_empty() {
        "competitor".into()
    } else {
        slug(name)
    };
    let base = book_dir(dir).join("shots").join("reference").join(folder);
    ctx.tree(&base, true)
        .iter()
        .any(|path| image_file(path) && path.metadata().map(|m| m.len() > 0).unwrap_or(false))
}

fn competitors_with_data_with_ctx(ctx: &BuildCache, s: &Spec, dir: &Path) -> usize {
    let ccs = countries(s);
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|c| {
            let name = opt_string(get(c, "name")).unwrap_or_default();
            ccs.iter().any(|cc| {
                ctx.store_meta(dir, &name, cc)
                    .map(|m| !m.is_not_sold())
                    .unwrap_or(false)
            }) || reference_capture_data(ctx, dir, &name)
                || !captures(ctx, c, "landing", dir).is_empty()
        })
        .count()
}

pub fn competitors_with_data(s: &Spec, dir: &Path) -> usize {
    let ctx = BuildCache::new();
    competitors_with_data_with_ctx(&ctx, s, dir)
}

fn thin_competitor_warning_with_ctx(ctx: &BuildCache, s: &Spec, dir: &Path) -> Option<String> {
    let count = competitors_with_data_with_ctx(ctx, s, dir);
    (count < 3).then(|| format!("thin set: {count} competitors with data; run appbook discover"))
}

pub fn thin_competitor_warning(s: &Spec, dir: &Path) -> Option<String> {
    let ctx = BuildCache::new();
    thin_competitor_warning_with_ctx(&ctx, s, dir)
}

fn norm_stem(f: &Path) -> String {
    f.file_stem()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_lowercase()
}

fn strip_width(f: &Path) -> String {
    SIZE_SUFFIX_RE.replace(&norm_stem(f), "").to_string()
}

fn norm_locale(tag: &str) -> String {
    tag.replace('_', "-").to_ascii_lowercase()
}

fn locale_base(tag: &str) -> &str {
    tag.split('-').next().unwrap_or(tag)
}

/// The declared locale a folder names. Exact spelling wins; a bare language and its regional
/// form name one another (`de` is `de-DE`, and `de-DE` is `de`), while two regions do not.
fn match_locale_token(token: &str, locales: &[String]) -> Option<String> {
    let token = norm_locale(token);
    if let Some(exact) = locales.iter().find(|l| norm_locale(l) == token) {
        return Some(exact.clone());
    }
    let base = locale_base(&token);
    if !token.contains('-') {
        return locales
            .iter()
            .find(|l| locale_base(&norm_locale(l)) == base)
            .cloned();
    }
    locales.iter().find(|l| norm_locale(l) == base).cloned()
}

/// The spellings a file name may use, longest first: every declared spelling, plus a declared
/// regional spelling's bare language when that bare spelling is not declared itself.
fn build_locale_spellings(locales: &[String]) -> LocaleSpellings {
    let exact: HashSet<String> = locales.iter().map(|l| norm_locale(l)).collect();
    let mut spellings = Vec::<(String, String)>::new();
    for loc in locales {
        let spelling = norm_locale(loc);
        if !spellings.iter().any(|(known, _)| known == &spelling) {
            spellings.push((spelling, loc.clone()));
        }
    }
    for loc in locales {
        let spelling = norm_locale(loc);
        let Some((base, _)) = spelling.split_once('-') else {
            continue;
        };
        if !exact.contains(base) && !spellings.iter().any(|(known, _)| known == base) {
            spellings.push((base.to_string(), loc.clone()));
        }
    }
    spellings.sort_by_key(|x| Reverse(x.0.len()));
    spellings
}

fn locale_suffix_in_stem(stem: &str, spellings: &[(String, String)]) -> Option<(String, usize)> {
    let stem = stem.replace('_', "-").to_ascii_lowercase();
    for (spelling, locale) in spellings {
        let suffix = format!("-{spelling}");
        if stem.len() > suffix.len() && stem.ends_with(&suffix) {
            return Some((locale.clone(), suffix.len()));
        }
    }
    None
}

fn locale_suffix(ctx: &BuildCache, file: &Path, locales: &[String]) -> Option<(String, usize)> {
    let spellings = ctx.locale_spellings(locales);
    locale_suffix_in_stem(&strip_width(file), &spellings)
}

#[derive(Clone, Debug, Default)]
struct PathLanguage {
    locale: Option<String>,
    suffix_len: usize,
    folder: Option<usize>,
}

/// The one language rule for boards and captures inside a project: a locale suffix in the
/// file name first, then the nearest folder naming a declared locale; parent steps leading
/// outside the yaml's own folder say nothing. `locale` is empty when no declared locale matched.
fn path_language_in_rel(
    ctx: &BuildCache,
    file: &Path,
    rel: &str,
    locales: &[String],
) -> PathLanguage {
    if let Some((locale, suffix_len)) = locale_suffix(ctx, file, locales) {
        return PathLanguage {
            locale: Some(locale),
            suffix_len,
            folder: None,
        };
    }
    let parts = visible_path_parts(rel);
    for (i, part) in parts[..parts.len().saturating_sub(1)].iter().rev() {
        if let Some(locale) = match_locale_token(part, locales) {
            return PathLanguage {
                locale: Some(locale),
                suffix_len: 0,
                folder: Some(*i),
            };
        }
    }
    PathLanguage::default()
}

fn path_language(ctx: &BuildCache, dir: &Path, file: &Path, locales: &[String]) -> PathLanguage {
    let rel = ctx.rel(dir, file).replace('\\', "/");
    path_language_in_rel(ctx, file, &rel, locales)
}

fn path_locale(ctx: &BuildCache, dir: &Path, file: &Path, locales: &[String]) -> Option<String> {
    path_language(ctx, dir, file, locales)
        .locale
        .or_else(|| locales.first().cloned())
}

fn logical_key_width_and_language(
    ctx: &BuildCache,
    dir: &Path,
    file: &Path,
    locales: &[String],
    keep_width: bool,
) -> (String, PathLanguage) {
    let mut key = ctx.rel(dir, file).replace('\\', "/");
    let language = path_language_in_rel(ctx, file, &key, locales);
    if let Some(pos) = key.rfind('.') {
        key.truncate(pos);
    }
    let width_len = SIZE_SUFFIX_RE.find(&key).map_or(0, |m| m.len());
    if !keep_width {
        key.truncate(key.len() - width_len);
    }
    if language.suffix_len > 0 {
        if keep_width && width_len > 0 {
            let end = key.len() - width_len;
            key.replace_range(end.saturating_sub(language.suffix_len)..end, "");
        } else {
            key.truncate(key.len().saturating_sub(language.suffix_len));
        }
    } else if let Some(folder) = language.folder {
        let mut parts: Vec<&str> = key.split('/').collect();
        if folder + 1 < parts.len() {
            parts.remove(folder);
            key = parts.join("/");
        }
    }
    (key, language)
}

fn logical_key_width(
    ctx: &BuildCache,
    dir: &Path,
    file: &Path,
    locales: &[String],
    keep_width: bool,
) -> String {
    logical_key_width_and_language(ctx, dir, file, locales, keep_width).0
}

fn logical_key(ctx: &BuildCache, dir: &Path, file: &Path, locales: &[String]) -> String {
    logical_key_width(ctx, dir, file, locales, true)
}

/// The screen identity of a capture: its width is noise, while the shared language rule
/// removes the same suffix or language folder as it does for a board.
fn capture_logical_key(ctx: &BuildCache, dir: &Path, file: &Path, locales: &[String]) -> String {
    logical_key_width(ctx, dir, file, locales, false)
}

fn phone_board_file(ctx: &BuildCache, dir: &Path, file: &Path) -> bool {
    let foldered = ctx
        .relative_path(dir, file)
        .split('/')
        .any(|part| part == "phone" || part == "ios");
    let stem = file
        .file_stem()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let named = stem.split(|c: char| !c.is_alphanumeric()).any(|part| {
        part == "390"
            || part == "narrow"
            || part.strip_prefix("390x").is_some_and(|height| {
                !height.is_empty() && height.chars().all(|c| c.is_ascii_digit())
            })
    });
    foldered || named
}

/// The boards of one step: a glob or a list, bare or under `boards`.
fn step_boards(step: &Value) -> Option<&Value> {
    if step.is_mapping() {
        prop(Some(step), "boards")
    } else {
        Some(step)
    }
}

/// The width a web-map row is drawn at: its own, else what the name of its `now` picture says.
fn web_row_width(row: &serde_json::Value) -> u32 {
    let now = row.get("now").and_then(|x| x.as_str()).unwrap_or("");
    let named = if now.contains("390") { 390 } else { 1280 };
    row.get("width").and_then(|x| x.as_u64()).unwrap_or(named) as u32
}

fn boards_with_ctx(ctx: &BuildCache, s: &Spec, dir: &Path) -> Vec<Board> {
    let out = book_dir(dir);
    let locales = string_list(get(s, "market.locales"));
    let mut all = Vec::new();
    #[allow(clippy::too_many_arguments)]
    fn push_board(
        ctx: &BuildCache,
        out: &Path,
        dir: &Path,
        locales: &[String],
        all: &mut Vec<Board>,
        section: &str,
        file: PathBuf,
        size: &str,
    ) {
        let (w, h) = if size == "web" && !phone_board_file(ctx, dir, &file) {
            WEB_SIZE
        } else {
            PHONE_SIZE
        };
        let relpath = ctx.rel(dir, &file).replace('\\', "/");
        let mut stem = relpath.clone();
        for ext in [".html", ".htm"] {
            if stem.to_lowercase().ends_with(ext) {
                stem.truncate(stem.len() - ext.len());
            }
        }
        stem = stem.replace("../", "_up/");
        let loc = path_locale(ctx, dir, &file, locales);
        all.push(Board {
            section: section.into(),
            href: url(&ctx.relative_path(out, &file)),
            shot: format!("shots/{stem}-{w}.jpg"),
            file,
            w,
            h,
            locale: loc,
        });
    }
    if let Some(screens) = get(s, "screens").and_then(Value::as_sequence) {
        for sc in screens {
            let section = opt_string(prop(Some(sc), "section")).unwrap_or_else(|| "Section".into());
            let size = opt_string(prop(Some(sc), "size")).unwrap_or_else(|| "phone".into());
            for f in ctx
                .scan_files(dir, prop(Some(sc), "boards"), false)
                .into_iter()
                .filter(|f| html_file(f))
            {
                push_board(ctx, &out, dir, &locales, &mut all, &section, f, &size);
            }
        }
    }
    let add_book = |book: Option<&Mapping>, fallback: &str, all: &mut Vec<Board>| {
        if let Some(book) = book {
            if let Some(sections) = book.get(yaml_key("sections")).and_then(Value::as_sequence) {
                for sc in sections {
                    let section =
                        opt_string(prop(Some(sc), "section")).unwrap_or_else(|| "Section".into());
                    let size =
                        opt_string(prop(Some(sc), "size")).unwrap_or_else(|| fallback.into());
                    let steps = prop(Some(sc), "steps").and_then(Value::as_sequence);
                    let inputs = steps.into_iter().flatten().map(step_boards);
                    for f in std::iter::once(prop(Some(sc), "boards"))
                        .chain(inputs)
                        .flat_map(|input| ctx.scan_files(dir, input, false))
                        .filter(|f| html_file(f))
                    {
                        push_board(ctx, &out, dir, &locales, all, &section, f, &size);
                    }
                }
            }
            if let Some(flows) = book.get(yaml_key("flows")).and_then(Value::as_sequence) {
                for fl in flows {
                    for raw in listify(prop(Some(fl), "boards")) {
                        let file = dir.join(raw);
                        if file.exists() && html_file(&file) {
                            push_board(ctx, &out, dir, &locales, all, "Flow", file, fallback);
                        }
                    }
                }
            }
        }
    };
    add_book(part_obj(s, "mobile"), "phone", &mut all);
    add_book(part_obj(s, "desktop"), "web", &mut all);
    add_book(part_obj(s, "web"), "web", &mut all);
    if let Some(web) = part_obj(s, "web") {
        if let Some(map_path) = opt_string(web.get(yaml_key("map"))) {
            let mp = dir.join(&map_path);
            if let Ok(rows) = serde_json::from_str::<Vec<serde_json::Value>>(
                &fs::read_to_string(&mp).unwrap_or_default(),
            ) {
                let base = opt_string(web.get(yaml_key("base")))
                    .map(|b| dir.join(b))
                    .unwrap_or_else(|| mp.parent().unwrap_or(dir).to_path_buf());
                for row in rows {
                    if let Some(target) = row.get("target").and_then(|x| x.as_str()) {
                        let file = base.join(target);
                        if file.exists() && html_file(&file) {
                            let size = if web_row_width(&row) <= 500 {
                                "phone"
                            } else {
                                "web"
                            };
                            push_board(ctx, &out, dir, &locales, &mut all, "Web", file, size);
                        }
                    }
                }
            }
        }
    }
    let mut seen = HashSet::new();
    all.into_iter()
        .filter(|b| seen.insert(format!("{}\0{}", b.file.display(), b.w)))
        .collect()
}

pub fn boards(s: &Spec, dir: &Path) -> Vec<Board> {
    let ctx = BuildCache::new();
    boards_with_ctx(&ctx, s, dir)
}

fn filter(name: &str, label: &str, opts: &[(String, String)], on: &str) -> String {
    if opts.len() < 2 {
        return String::new();
    }
    let mut all = opts.to_vec();
    all.push((String::new(), "All".into()));
    let inputs = all
        .iter()
        .map(|(v, t)| {
            format!(
                "<label><input type=\"radio\" name=\"{name}\" value=\"{}\"{}>{}</label>",
                e(v),
                if v == on { " checked" } else { "" },
                e(t)
            )
        })
        .join("");
    format!(
        "<form class=\"flt\" data-flt=\"{name}\"><span>{}</span>{inputs}</form>",
        e(label)
    )
}

const COMPARE_CSS: &str = include_str!("compare.css");
const COMPARE_PANEL_CSS: &str = include_str!("compare_panel.css");
const COMPARE_PANEL_SCRIPT: &str = include_str!("compare_panel.js");

fn has_competitors(s: &Spec) -> bool {
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .is_some_and(|xs| !xs.is_empty())
}

#[derive(Clone)]
struct PanelSet {
    id: String,
    alias: Option<String>,
    label: String,
    cc: String,
    ad: bool,
    frames: Vec<MockFrame>,
}

fn parse_locale_segment(seg: &str) -> Option<String> {
    let norm = seg.to_ascii_lowercase().replace('_', "-");
    let parts: Vec<&str> = norm.split('-').collect();
    let lang = parts[0];
    let lang_ok = (lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_alphabetic()))
        || lang == "fil"
        || (parts.len() >= 2 && lang.len() == 3 && lang.bytes().all(|b| b.is_ascii_alphabetic()));
    if !lang_ok {
        return None;
    }
    let rest_ok = parts[1..].iter().all(|p| {
        (p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
            || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
            || (p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()))
    });
    rest_ok.then_some(norm)
}

fn extract_folder_tag(folder: &str, loc_lang: Option<&str>) -> Option<String> {
    let parsed: Vec<String> = folder
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .filter_map(parse_locale_segment)
        .filter(|tag| loc_lang.is_none_or(|want| tag.split('-').next().unwrap_or(tag) == want))
        .collect();
    parsed
        .iter()
        .find(|t| locale_region(t).is_some())
        .or_else(|| parsed.first())
        .cloned()
}

fn locale_region(tag: &str) -> Option<&str> {
    tag.split('-').skip(1).find(|p| {
        (p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
            || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn match_region(region: &str, ccs: &[String]) -> Option<String> {
    let has = |code: &str| ccs.iter().find(|c| c.eq_ignore_ascii_case(code)).cloned();
    if region == "419" {
        for cand in ["mx", "ar", "co", "cl", "pe"] {
            if let Some(hit) = has(cand) {
                return Some(hit);
            }
        }
        None
    } else if region.len() == 2 {
        has(region)
    } else {
        None
    }
}

fn language_countries(tag: &str) -> Option<&'static [&'static str]> {
    if tag.starts_with("zh-hant") {
        return Some(&["tw", "hk", "cn", "sg"]);
    }
    if tag.starts_with("zh-hans") {
        return Some(&["cn", "sg", "tw", "hk"]);
    }
    let lang = tag.split('-').next().unwrap_or(tag);
    match lang {
        "en" => Some(&["us", "gb", "au", "ca", "nz", "ie", "sg", "za"]),
        "de" => Some(&["de", "at", "ch"]),
        "fr" => Some(&["fr", "be", "ch", "ca"]),
        "es" => Some(&["es", "mx", "ar", "co", "cl", "pe"]),
        "pt" => Some(&["br", "pt"]),
        "it" => Some(&["it", "ch"]),
        "nl" => Some(&["nl", "be"]),
        "sv" => Some(&["se"]),
        "da" => Some(&["dk"]),
        "nb" | "nn" | "no" => Some(&["no"]),
        "fi" => Some(&["fi"]),
        "is" => Some(&["is"]),
        "cs" => Some(&["cz"]),
        "sk" => Some(&["sk"]),
        "pl" => Some(&["pl"]),
        "hu" => Some(&["hu"]),
        "ro" => Some(&["ro"]),
        "bg" => Some(&["bg"]),
        "hr" => Some(&["hr"]),
        "sl" => Some(&["si"]),
        "sr" => Some(&["rs"]),
        "uk" => Some(&["ua"]),
        "ru" => Some(&["ru"]),
        "el" => Some(&["gr"]),
        "tr" => Some(&["tr"]),
        "he" | "iw" => Some(&["il"]),
        "ar" => Some(&["sa", "ae", "eg"]),
        "zh" => Some(&["cn", "tw", "hk", "sg"]),
        "ja" => Some(&["jp"]),
        "ko" => Some(&["kr"]),
        "vi" => Some(&["vn"]),
        "th" => Some(&["th"]),
        "id" => Some(&["id"]),
        "ms" => Some(&["my"]),
        "tl" | "fil" => Some(&["ph"]),
        "hi" => Some(&["in"]),
        "ca" => Some(&["es"]),
        "et" => Some(&["ee"]),
        "lv" => Some(&["lv"]),
        "lt" => Some(&["lt"]),
        "be" => Some(&["by"]),
        "kk" => Some(&["kz"]),
        _ => None,
    }
}

fn language_includes_country(tag: &str, cc: &str) -> bool {
    let lang = tag.split('-').next().unwrap_or(tag);
    match language_countries(tag) {
        Some(list) => list.iter().any(|c| c.eq_ignore_ascii_case(cc)),
        None => lang.eq_ignore_ascii_case(cc),
    }
}

fn match_language(tag: &str, ccs: &[String]) -> Option<String> {
    let has = |code: &str| ccs.iter().find(|c| c.eq_ignore_ascii_case(code)).cloned();
    let lang = tag.split('-').next().unwrap_or(tag);
    match language_countries(tag) {
        Some(preferred) => preferred.iter().find_map(|cand| has(cand)),
        None => has(lang),
    }
}

fn folder_language_country(folder: &str, tag: &str) -> Option<String> {
    folder
        .split(['/', '\\'])
        .filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(str::to_ascii_lowercase)
        .find(|low| low != tag && language_includes_country(tag, low))
}

fn country_for_locale(folder: &str, loc: &str, ccs: &[String]) -> (String, bool) {
    let loc_tag = parse_locale_segment(loc);
    let loc_lang = loc_tag.as_deref().map(|t| t.split('-').next().unwrap_or(t));
    let dir_tag = extract_folder_tag(folder, loc_lang);
    let dir_region: Option<String> = dir_tag.as_deref().and_then(|t| {
        locale_region(t)
            .map(str::to_string)
            .or_else(|| folder_language_country(folder, t))
    });
    let loc_region = loc_tag.as_deref().and_then(locale_region);

    if let Some(r) = dir_region.as_deref() {
        if let Some(hit) = match_region(r, ccs) {
            return (hit, true);
        }
    }
    if let Some(r) = loc_region {
        if let Some(hit) = match_region(r, ccs) {
            return (hit, true);
        }
    }
    if dir_tag.is_none() {
        for seg in folder.split(['/', '\\']).filter(|s| !s.is_empty()) {
            if seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic()) {
                if let Some(hit) = match_region(&seg.to_ascii_lowercase(), ccs) {
                    return (hit, true);
                }
            }
        }
    }
    let any_named_region = dir_region.is_some() || loc_region.is_some();
    for tag in [dir_tag.as_deref(), loc_tag.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(hit) = match_language(tag, ccs) {
            return (hit, !any_named_region);
        }
    }
    (ccs.first().cloned().unwrap_or_else(|| "us".into()), false)
}

fn competitor_store_screenshots(
    ctx: &BuildCache,
    c: &Value,
    dir: &Path,
    cname: &str,
    cc: &str,
    primary: &str,
) -> Vec<PathBuf> {
    let live = live_store_screenshots(ctx, dir, cname, cc, primary);
    if !live.is_empty() {
        return live;
    }
    captures(ctx, c, "store", dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardKind {
    Header,
    Search,
    Phone,
}

impl CardKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "header" => Some(Self::Header),
            "search" => Some(Self::Search),
            "phone" => Some(Self::Phone),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::Search => "search",
            Self::Phone => "phone",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CardFile {
    Found(String),
    None,
    Missing(String),
}

#[derive(Clone, Debug)]
struct StoreCard {
    kind: CardKind,
    file: CardFile,
    medium: Option<String>,
    date: Option<String>,
    source: Option<String>,
    source_href: Option<String>,
    source_label: Option<String>,
    country: Option<String>,
    note: Option<String>,
}

impl StoreCard {
    fn to_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("kind".into(), serde_json::json!(self.kind.as_str()));
        match &self.file {
            CardFile::Found(src) => {
                m.insert("state".into(), serde_json::json!("found"));
                m.insert("src".into(), serde_json::json!(src));
            }
            CardFile::None => {
                m.insert("state".into(), serde_json::json!("none"));
            }
            CardFile::Missing(raw) => {
                m.insert("state".into(), serde_json::json!("missing"));
                m.insert("missing".into(), serde_json::json!(raw));
            }
        }
        if let Some(v) = &self.medium {
            m.insert("medium".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.date {
            m.insert("date".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.source {
            m.insert("source".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.source_href {
            m.insert("source_href".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.source_label {
            m.insert("source_label".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.country {
            m.insert("country".into(), serde_json::json!(v));
        }
        if let Some(v) = &self.note {
            m.insert("note".into(), serde_json::json!(v));
        }
        serde_json::Value::Object(m)
    }
}

fn opt_trimmed(v: Option<&Value>) -> Option<String> {
    opt_string(v)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn has_valid_yaml_store_cards_list(raw: Option<&Value>) -> bool {
    let Some(Value::Sequence(items)) = raw else {
        return false;
    };
    items.iter().any(|entry| {
        entry.is_mapping()
            && opt_trimmed(prop(Some(entry), "kind"))
                .and_then(|k| CardKind::parse(&k))
                .is_some()
    })
}

fn has_any_store_cards(s: &Spec) -> bool {
    if has_valid_yaml_store_cards_list(get(s, "app.store.cards")) {
        return true;
    }
    get(s, "competitors")
        .and_then(Value::as_sequence)
        .map(|cs| {
            cs.iter()
                .any(|c| has_valid_yaml_store_cards_list(prop(Some(c), "store_cards")))
        })
        .unwrap_or(false)
}

fn parse_store_cards_list(
    ctx: &BuildCache,
    dir: &Path,
    out: Option<&Path>,
    owner: &str,
    raw: Option<&Value>,
    warnings: &mut Vec<String>,
) -> Vec<StoreCard> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return vec![];
    };
    let Some(items) = raw.as_sequence() else {
        warnings.push(format!("{owner}: expected a list of store cards"));
        return vec![];
    };
    let mut cards = Vec::with_capacity(items.len());
    for (i, entry) in items.iter().enumerate() {
        if !entry.is_mapping() {
            warnings.push(format!("{owner}[{i}]: expected a mapping with kind"));
            continue;
        }
        let Some(raw_kind) = opt_trimmed(prop(Some(entry), "kind")) else {
            warnings.push(format!(
                "{owner}[{i}]: missing store card kind (expected header, search, or phone)"
            ));
            continue;
        };
        let Some(kind) = CardKind::parse(&raw_kind) else {
            warnings.push(format!(
                "{owner}[{i}]: unknown store card kind \"{raw_kind}\" (expected header, search, or phone)"
            ));
            continue;
        };
        let file = match opt_trimmed(prop(Some(entry), "file")) {
            None => CardFile::None,
            Some(raw_file) => {
                let abs = dir.join(&raw_file);
                if ctx.is_file(&abs) {
                    let src = out.map(|o| ctx.rel_media(o, &abs)).unwrap_or_default();
                    CardFile::Found(src)
                } else {
                    warnings.push(format!("{owner}[{i}]: missing file \"{raw_file}\""));
                    CardFile::Missing(raw_file)
                }
            }
        };
        let medium = opt_trimmed(prop(Some(entry), "medium"));
        let date = opt_trimmed(prop(Some(entry), "date"));
        let source = opt_trimmed(prop(Some(entry), "source"));
        let (source_href, source_label) = match &source {
            Some(src) if http_url(src) => {
                let stripped = HTTP_PREFIX_RE.replace(src, "").to_string();
                let label = if stripped.is_empty() {
                    src.clone()
                } else {
                    stripped
                };
                (Some(src.clone()), Some(label))
            }
            _ => (None, None),
        };
        let country = opt_trimmed(prop(Some(entry), "country")).map(|c| c.to_ascii_lowercase());
        let note = opt_trimmed(prop(Some(entry), "note"));
        cards.push(StoreCard {
            kind,
            file,
            medium,
            date,
            source,
            source_href,
            source_label,
            country,
            note,
        });
    }
    cards
}

fn store_card_warnings_with_ctx(ctx: &BuildCache, s: &Spec, dir: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    parse_store_cards_list(
        ctx,
        dir,
        None,
        "app.store.cards",
        get(s, "app.store.cards"),
        &mut warnings,
    );
    if let Some(cs) = get(s, "competitors").and_then(Value::as_sequence) {
        for (i, c) in cs.iter().enumerate() {
            let cname = opt_trimmed(prop(Some(c), "name"));
            let owner = match cname {
                Some(name) => format!("{name} store_cards"),
                None => format!("competitors.{i}.store_cards"),
            };
            parse_store_cards_list(
                ctx,
                dir,
                None,
                &owner,
                prop(Some(c), "store_cards"),
                &mut warnings,
            );
        }
    }
    warnings
}

pub fn store_card_warnings(s: &Spec, dir: &Path) -> Vec<String> {
    let ctx = BuildCache::new();
    store_card_warnings_with_ctx(&ctx, s, dir)
}

fn competitor_on_search(ctx: &BuildCache, c: &Value, dir: &Path) -> bool {
    !not_on_store(c) || !captures(ctx, c, "store", dir).is_empty()
}

fn first_letter(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "A".into())
}

fn strip(ctx: &BuildCache, files: &[PathBuf], from: &Path, alt: &str) -> String {
    if files.is_empty() {
        return String::new();
    }
    let imgs = files
        .iter()
        .map(|f| {
            let r = e(url(&ctx.relative_path(from, f)));
            format!("<a href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"{}\"></a>", e(alt))
        })
        .join("");
    format!("<div class=\"strip\">{imgs}</div>")
}

fn topics(cs: &[Value]) -> Vec<String> {
    let mut seen = BTreeMap::<String, String>::new();
    for c in cs {
        if let Some(caps) = obj(prop(Some(c), "captures")) {
            for (k, v) in caps {
                let topic = value_string(k);
                if topic.trim().eq_ignore_ascii_case("beside") || !v.is_string() {
                    continue;
                }
                seen.entry(topic.trim().to_lowercase()).or_insert(topic);
            }
        }
    }
    seen.into_values().collect()
}

fn captures(ctx: &BuildCache, c: &Value, topic: &str, dir: &Path) -> Vec<PathBuf> {
    let Some(caps) = obj(prop(Some(c), "captures")) else {
        return vec![];
    };
    for (k, v) in caps {
        if value_string(k).trim().eq_ignore_ascii_case(topic.trim()) {
            if let Some(d) = v.as_str() {
                return (*ctx.images(&dir.join(d))).clone();
            }
        }
    }
    vec![]
}

fn ul(xs: Option<&Value>, linkify: bool) -> String {
    let xs = match xs.and_then(Value::as_sequence) {
        Some(xs) if !xs.is_empty() => xs,
        _ => return String::new(),
    };
    let items = xs
        .iter()
        .map(|x| {
            let text = value_string(x);
            let inner = if linkify && http_url(&text) {
                let label = HTTP_PREFIX_RE.replace(&text, "").to_string();
                format!(
                    "<a href=\"{}\" target=\"_blank\">{}</a>",
                    e(&text),
                    e(label)
                )
            } else {
                e(text)
            };
            format!("<li>{inner}</li>")
        })
        .join("");
    format!("<ul class=\"t\">{items}</ul>")
}

fn sources_html(c: &Value) -> String {
    let Some(s) = prop(Some(c), "sources") else {
        return String::new();
    };
    let mut out = String::new();
    if s.is_sequence() {
        out.push_str(&ul(Some(s), true));
    } else if let Some(m) = s.as_mapping() {
        for (k, v) in m {
            let body = ul(Some(v), true);
            if !body.is_empty() {
                out.push_str(&format!("<b>{}</b>{body}", e(value_string(k))));
            }
        }
    }
    out
}

fn review_block(rs: Option<&Vec<Review>>) -> String {
    let Some(rs) = rs else {
        return "<p class=\"none\">None yet.</p>".into();
    };
    if rs.is_empty() {
        return "<p class=\"none\">No reviews in this store.</p>".into();
    }
    let counts = (1..=5)
        .rev()
        .map(|n| format!("{n}★ {}", rs.iter().filter(|r| r.rating == n).count()))
        .collect::<Vec<_>>()
        .join(" · ");
    let li = |r: &Review| {
        format!(
            "<li><b>{}</b> · {}★<br>{}</li>",
            e(&r.title),
            r.rating,
            e(&r.body)
        )
    };
    let mut low: Vec<_> = rs.iter().filter(|r| r.rating < 5).collect();
    low.sort_by_key(|r| r.rating);
    let low = low.into_iter().take(5).map(li).join("");
    let top = rs.iter().filter(|r| r.rating == 5).take(5).map(li).join("");
    let mut out = format!("<p class=\"note\">{counts} of {} recent</p>", rs.len());
    if !low.is_empty() {
        out.push_str(&format!("<h4>Lowest rated</h4><ul class=\"t\">{low}</ul>"));
    }
    if !top.is_empty() {
        out.push_str(&format!("<h4>Five stars</h4><ul class=\"t\">{top}</ul>"));
    }
    out
}

fn meta_ads(name: &str, cc: &str) -> String {
    format!("https://www.facebook.com/ads/library/?active_status=all&ad_type=all&country={}&q={}&search_type=keyword_unordered", cc.to_uppercase(), encode_segment(name))
}

fn creatives_row(ctx: &BuildCache, c: &Value, ccs: &[String], dir: &Path, out: &Path) -> String {
    let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
    let mine = match prop(Some(c), "sources") {
        Some(Value::Mapping(m)) => listify(m.get(yaml_key("creatives"))),
        _ => vec![],
    }
    .into_iter()
    .filter(|u| http_url(u))
    .collect::<Vec<_>>();
    let files = ctx.images(&dir.join("creatives").join(slug(&name)));
    let chip = |u: &str, t: String, cc: Option<&str>| {
        format!(
            "<a href=\"{}\" target=\"_blank\"{}>{}</a>",
            e(u),
            cc.map(|cc| format!(" data-country=\"{}\"", e(cc)))
                .unwrap_or_default(),
            e(t)
        )
    };
    let mut chips = mine
        .iter()
        .map(|u| chip(u, HTTP_PREFIX_RE.replace(u, "").to_string(), None))
        .collect::<Vec<_>>();
    chips.extend(ccs.iter().map(|cc| {
        chip(
            &meta_ads(&name, cc),
            format!(
                "Meta Ad Library{}",
                if ccs.len() > 1 {
                    format!(" · {}", cc.to_uppercase())
                } else {
                    String::new()
                }
            ),
            Some(cc),
        )
    }));
    let body = if !files.is_empty() {
        strip(ctx, &files, out, &format!("{name}: creatives"))
    } else if mine.is_empty() {
        "<p class=\"none\">None yet.</p>".into()
    } else {
        String::new()
    };
    format!(
        "<div class=\"row\"><h3>{}</h3>{body}<div class=\"chips\">{}</div></div>",
        e(name),
        chips.join("")
    )
}

pub fn capture_error_path(shot: &Path) -> PathBuf {
    let mut s = shot.as_os_str().to_os_string();
    s.push(".err");
    PathBuf::from(s)
}

fn read_capture_error(shot: &Path) -> Option<String> {
    fs::read_to_string(capture_error_path(shot))
        .ok()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
}

enum LandingSlot {
    Image(PathBuf),
    Missing(String),
}

fn file_width(file: &Path) -> Option<u32> {
    WIDTH_SUFFIX_RE
        .captures(
            file.file_name()
                .and_then(|x| x.to_str())
                .unwrap_or_default(),
        )
        .and_then(|c| c.get(1)?.as_str().parse::<u32>().ok())
}

fn is_home_like(file: &Path) -> bool {
    let stem = strip_width(file);
    stem == "home" || stem == "index"
}

fn pick_landing_file(
    files: &[PathBuf],
    w: u32,
    allow_unsuffixed_for_desktop: bool,
) -> Option<PathBuf> {
    let pick_best = |xs: Vec<&PathBuf>| -> Option<PathBuf> {
        xs.iter()
            .find(|f| is_home_like(f))
            .or_else(|| xs.first())
            .map(|f| (*f).clone())
    };
    let exact: Vec<&PathBuf> = files.iter().filter(|f| file_width(f) == Some(w)).collect();
    if let Some(hit) = pick_best(exact) {
        return Some(hit);
    }
    if w == 1280 {
        let wide: Vec<&PathBuf> = files
            .iter()
            .filter(|f| file_width(f) == Some(1440))
            .collect();
        if let Some(hit) = pick_best(wide) {
            return Some(hit);
        }
        if allow_unsuffixed_for_desktop {
            let unsuffixed: Vec<&PathBuf> =
                files.iter().filter(|f| file_width(f).is_none()).collect();
            if let Some(hit) = pick_best(unsuffixed) {
                return Some(hit);
            }
        }
    }
    None
}

fn resolve_app_landing(ctx: &BuildCache, s: &Spec, dir: &Path, out: &Path, w: u32) -> LandingSlot {
    let landing_dir = out.join("shots").join("landing");
    if let Some(landing) = part_obj(s, "landing") {
        let manual = ctx.scan_files(dir, landing.get(yaml_key("shots")), true);
        if let Some(hit) = pick_landing_file(&manual, w, true) {
            return LandingSlot::Image(hit);
        }
        let urls: Vec<String> = string_list(landing.get(yaml_key("url")))
            .into_iter()
            .filter(|u| http_url(u))
            .collect();
        for u in &urls {
            let shot = landing_dir.join(format!("{}-{w}.jpg", crate::detect::page_name(u)));
            if ctx.is_file(&shot) {
                return LandingSlot::Image(shot);
            }
        }
        let generated = ctx.tree(&landing_dir, true);
        if let Some(hit) = pick_landing_file(&generated, w, false) {
            return LandingSlot::Image(hit);
        }
        if let Some(first) = urls.first() {
            let shot = landing_dir.join(format!("{}-{w}.jpg", crate::detect::page_name(first)));
            if let Some(reason) = read_capture_error(&shot) {
                return LandingSlot::Missing(format!("no landing captured: {reason}"));
            }
            return LandingSlot::Missing("no landing captured".into());
        }
        if !manual.is_empty() {
            return LandingSlot::Missing(format!("no {w} px landing captured"));
        }
        return LandingSlot::Missing("no landing captured: no URL".into());
    }
    let generated = ctx.tree(&landing_dir, true);
    if let Some(hit) = pick_landing_file(&generated, w, false) {
        return LandingSlot::Image(hit);
    }
    LandingSlot::Missing("no landing captured: no URL".into())
}

fn resolve_competitor_landing(
    ctx: &BuildCache,
    c: &Value,
    dir: &Path,
    out: &Path,
    w: u32,
) -> LandingSlot {
    let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
    let comp_slug = if slug(&name).is_empty() {
        "competitor".to_string()
    } else {
        slug(&name)
    };
    let ref_dir = out.join("shots").join("reference").join(&comp_slug);
    let urls: Vec<String> = string_list(prop(Some(c), "url"))
        .into_iter()
        .filter(|u| http_url(u))
        .collect();
    for u in &urls {
        let shot = ref_dir.join(format!("{}-{w}.jpg", crate::detect::page_name(u)));
        if ctx.is_file(&shot) {
            return LandingSlot::Image(shot);
        }
    }
    let generated = ctx.tree(&ref_dir, true);
    if let Some(hit) = pick_landing_file(&generated, w, false) {
        return LandingSlot::Image(hit);
    }
    let manual = captures(ctx, c, "landing", dir);
    if let Some(hit) = pick_landing_file(&manual, w, true) {
        return LandingSlot::Image(hit);
    }
    if let Some(first) = urls.first() {
        let shot = ref_dir.join(format!("{}-{w}.jpg", crate::detect::page_name(first)));
        if let Some(reason) = read_capture_error(&shot) {
            return LandingSlot::Missing(format!("no landing captured: {reason}"));
        }
        return LandingSlot::Missing("no landing captured".into());
    }
    if !manual.is_empty() {
        return LandingSlot::Missing(format!("no {w} px landing captured"));
    }
    LandingSlot::Missing("no landing captured: no URL".into())
}

fn landing_compare_row(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    you: Option<&Value>,
    cs: &[Value],
    w: u32,
) -> String {
    let cls = if w > 500 { "desktop" } else { "mobile" };
    let mut cards = String::new();
    let push_card = |cards: &mut String, name: &str, is_you: bool, slot: LandingSlot| {
        let label = if is_you {
            format!("{} (you)", e(name))
        } else {
            e(name)
        };
        let card_cls = if is_you { "cmp-card you" } else { "cmp-card" };
        match slot {
            LandingSlot::Image(file) => {
                let r = e(ctx.rel_media(out, &file));
                cards.push_str(&format!(
                    "<figure class=\"{card_cls}\" data-product=\"{}\"><div class=\"cmp-head\"><span class=\"cmp-name\">{label}</span><a href=\"{r}\" target=\"_blank\">open</a></div><div class=\"cmp-shot\"><a href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"{} landing ({w} px)\"></a></div></figure>",
                    e(name),
                    e(name),
                ));
            }
            LandingSlot::Missing(reason) => {
                cards.push_str(&format!(
                    "<figure class=\"{card_cls}\" data-product=\"{}\"><div class=\"cmp-head\"><span class=\"cmp-name\">{label}</span></div><div class=\"cmp-shot empty\">{}</div></figure>",
                    e(name),
                    e(&reason),
                ));
            }
        }
    };
    if let Some(y) = you {
        let name = opt_string(prop(Some(y), "name")).unwrap_or_else(|| "Your app".into());
        push_card(
            &mut cards,
            &name,
            true,
            resolve_app_landing(ctx, s, dir, out, w),
        );
    }
    for c in cs {
        let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
        push_card(
            &mut cards,
            &name,
            false,
            resolve_competitor_landing(ctx, c, dir, out, w),
        );
    }
    if cards.is_empty() {
        "<p class=\"none\">None yet.</p>".into()
    } else {
        format!("<div class=\"cmp-row {cls}\">{cards}</div>")
    }
}

const MAX_STORE_SCREENSHOTS: usize = 5;
const MAX_MOCK_COMPETITORS: usize = 4;

#[derive(Clone)]
struct MockFrame {
    file: PathBuf,
    slice: Option<(usize, usize)>,
}

struct CreativeSet {
    id: String,
    name: String,
    ad: bool,
    live: bool,
    final_set: bool,
    note: String,
    frames_by_cc: HashMap<String, Vec<MockFrame>>,
}

fn country_locale_candidates(s: &Spec, cc: &str) -> Vec<String> {
    let cc_low = cc.to_ascii_lowercase();
    let mut out = vec![cc_low.clone()];
    let mapped: &[&str] = match cc_low.as_str() {
        "us" => &["en-us", "en"],
        "gb" => &["en-gb", "en"],
        "au" => &["en-au", "en"],
        "ca" => &["en-ca", "en"],
        "my" => &["en-gb", "en-us", "en", "ms"],
        "de" | "at" | "ch" => &["de-de", "de"],
        "fr" => &["fr-fr", "fr"],
        "es" => &["es-es", "es"],
        "mx" => &["es-mx", "es"],
        "br" => &["pt-br", "pt"],
        "it" => &["it-it", "it"],
        "nl" => &["nl-nl", "nl"],
        "jp" => &["ja-jp", "ja"],
        "kr" => &["ko-kr", "ko"],
        "ru" => &["ru-ru", "ru"],
        "id" => &["id-id", "id"],
        _ => &[],
    };
    for x in mapped {
        if !out.iter().any(|y| y == x) {
            out.push((*x).to_string());
        }
    }
    let dflt = first_locale(s).to_ascii_lowercase();
    for x in [dflt.as_str(), "default", "*", "us", "en-us", "en"] {
        if !x.is_empty() && !out.iter().any(|y| y == x) {
            out.push(x.to_string());
        }
    }
    out
}

fn store_dir_for_locale(s: &Spec, loc: &str) -> Option<String> {
    let dirs = part_obj(s, "store").and_then(|m| obj(m.get(yaml_key("dirs"))))?;
    for (k, v) in dirs {
        if value_string(k).eq_ignore_ascii_case(loc) {
            return Some(value_string(v));
        }
    }
    None
}

fn resolve_pattern_for_country(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    raw: &str,
    cc: &str,
) -> Vec<PathBuf> {
    if raw.contains("{locale}") || raw.contains("{country}") {
        for cand in country_locale_candidates(s, cc) {
            let mut tries = Vec::new();
            if let Some(mapped) = store_dir_for_locale(s, &cand) {
                tries.push(mapped);
            }
            tries.push(cand.clone());
            if let Some((a, b)) = cand.split_once('-') {
                tries.push(format!("{a}-{}", b.to_uppercase()));
            }
            for loc in tries {
                for country_val in [cc.to_string(), cc.to_uppercase()] {
                    let expanded = raw
                        .replace("{locale}", &loc)
                        .replace("{country}", &country_val);
                    let found = ctx.scan_files(dir, Some(&Value::String(expanded)), true);
                    if !found.is_empty() {
                        return found;
                    }
                }
            }
        }
        return vec![];
    }
    ctx.scan_files(dir, Some(&Value::String(raw.to_string())), true)
}

fn store_meta_with_fallback(
    ctx: &BuildCache,
    dir: &Path,
    name: &str,
    cc: &str,
    primary: &str,
) -> Option<(String, Rc<StoreMeta>)> {
    if ctx.store_not_sold(dir, name, cc) {
        return None;
    }
    let mut tries = vec![cc.to_string()];
    if cc != "us" {
        tries.push("us".into());
    }
    if cc != primary && primary != "us" {
        tries.push(primary.to_string());
    }
    for try_cc in &tries {
        if let Some(meta) = ctx.store_meta(dir, name, try_cc) {
            if !meta.screenshots.is_empty() || meta.icon.is_some() || !meta.name.is_empty() {
                return Some((try_cc.clone(), meta));
            }
        }
    }
    for try_cc in tries {
        if let Some(meta) = ctx.store_meta(dir, name, &try_cc) {
            if !meta.is_not_sold() {
                return Some((try_cc, meta));
            }
        }
    }
    None
}

fn live_store_screenshots(
    ctx: &BuildCache,
    dir: &Path,
    name: &str,
    cc: &str,
    primary: &str,
) -> Vec<PathBuf> {
    if ctx.store_not_sold(dir, name, cc) {
        return vec![];
    }
    let mut tries = vec![cc.to_string()];
    if cc != "us" {
        tries.push("us".into());
    }
    if cc != primary && primary != "us" {
        tries.push(primary.to_string());
    }
    for try_cc in tries {
        if let Some(meta) = ctx.store_meta(dir, name, &try_cc) {
            if !meta.screenshots.is_empty() {
                return meta
                    .screenshots
                    .iter()
                    .map(|f| store_dir(dir).join(slug(name)).join(&try_cc).join(f))
                    .collect();
            }
        }
    }
    vec![]
}

fn expand_slices(files: Vec<PathBuf>, slices: usize) -> Vec<MockFrame> {
    if slices > 1 && !files.is_empty() {
        let mut out: Vec<MockFrame> = (0..slices)
            .map(|i| MockFrame {
                file: files[0].clone(),
                slice: Some((i, slices)),
            })
            .collect();
        for f in files.into_iter().skip(1) {
            out.push(MockFrame {
                file: f,
                slice: None,
            });
        }
        out
    } else {
        files
            .into_iter()
            .map(|f| MockFrame {
                file: f,
                slice: None,
            })
            .collect()
    }
}

fn resolve_set_frames(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    app_name: &str,
    set_val: &Value,
    cc: &str,
    primary: &str,
) -> Vec<MockFrame> {
    let slices = prop(Some(set_val), "slices")
        .and_then(Value::as_u64)
        .unwrap_or(1) as usize;
    let raw_frames = prop(Some(set_val), "frames");
    let is_live = raw_frames.is_none()
        || raw_frames
            .and_then(Value::as_str)
            .map(|x| x.trim().eq_ignore_ascii_case("live"))
            .unwrap_or(false);
    let files = if is_live {
        live_store_screenshots(ctx, dir, app_name, cc, primary)
    } else if let Some(Value::Mapping(m)) = raw_frames {
        let mut picked: Option<&Value> = None;
        for cand in country_locale_candidates(s, cc) {
            if let Some((_, v)) = m
                .iter()
                .find(|(k, _)| value_string(k).eq_ignore_ascii_case(&cand))
            {
                picked = Some(v);
                break;
            }
        }
        if picked.is_none() {
            picked = m.values().next();
        }
        let mut out = Vec::new();
        for raw in listify(picked) {
            for f in resolve_pattern_for_country(ctx, s, dir, &raw, cc) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        out
    } else {
        let mut out = Vec::new();
        for raw in listify(raw_frames) {
            for f in resolve_pattern_for_country(ctx, s, dir, &raw, cc) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        out
    };
    expand_slices(files, slices)
}

fn resolve_store_sets(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    app_name: &str,
    ccs: &[String],
    primary: &str,
) -> Vec<CreativeSet> {
    let has_live = ccs
        .iter()
        .any(|cc| !live_store_screenshots(ctx, dir, app_name, cc, primary).is_empty());
    let declared = get(s, "app.store.sets")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    let mut raw_sets: Vec<(String, bool, HashMap<String, Vec<MockFrame>>)> = Vec::new();
    let is_live = |st: &Value| {
        let name = opt_string(prop(Some(st), "name")).unwrap_or_default();
        let frames = prop(Some(st), "frames");
        name.eq_ignore_ascii_case("live")
            || frames.is_none()
            || frames
                .and_then(Value::as_str)
                .map(|x| x.trim().eq_ignore_ascii_case("live"))
                .unwrap_or(false)
    };
    let has_declared_live = declared.iter().any(is_live);
    let auto_live = has_live && !has_declared_live;
    if auto_live {
        let mut by_cc = HashMap::new();
        for cc in ccs {
            by_cc.insert(
                cc.clone(),
                expand_slices(live_store_screenshots(ctx, dir, app_name, cc, primary), 1),
            );
        }
        raw_sets.push(("Live".into(), false, by_cc));
    }
    if !declared.is_empty() {
        for (i, st) in declared.iter().enumerate() {
            let name =
                opt_string(prop(Some(st), "name")).unwrap_or_else(|| format!("Set {}", i + 1));
            let ad = prop(Some(st), "ad")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut by_cc = HashMap::new();
            for cc in ccs {
                by_cc.insert(
                    cc.clone(),
                    resolve_set_frames(ctx, s, dir, app_name, st, cc, primary),
                );
            }
            raw_sets.push((name, ad, by_cc));
        }
    } else if raw_sets.is_empty() {
        let frames_input = part_obj(s, "store").and_then(|m| m.get(yaml_key("frames")));
        let frames_patterns = listify(frames_input);
        if !frames_patterns.is_empty() {
            let mut by_cc = HashMap::new();
            let mut any = false;
            for cc in ccs {
                let mut files = Vec::new();
                for frames_pat in &frames_patterns {
                    for f in resolve_pattern_for_country(ctx, s, dir, frames_pat, cc) {
                        if !files.contains(&f) {
                            files.push(f);
                        }
                    }
                }
                if !files.is_empty() {
                    any = true;
                }
                by_cc.insert(cc.clone(), expand_slices(files, 1));
            }
            if any {
                raw_sets.push(("Store frames".into(), false, by_cc));
            }
        }
    }
    if raw_sets.is_empty() {
        let mut by_cc = HashMap::new();
        for cc in ccs {
            by_cc.insert(cc.clone(), vec![]);
        }
        raw_sets.push(("Store".into(), false, by_cc));
    }
    let mut used = HashSet::new();
    raw_sets
        .into_iter()
        .enumerate()
        .map(|(i, (name, ad, frames_by_cc))| {
            let decl = i
                .checked_sub(usize::from(auto_live))
                .and_then(|j| declared.get(j));
            let live = decl.map_or(auto_live && i == 0, is_live);
            let final_set = decl
                .and_then(|d| prop(Some(d), "final"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let note = opt_string(decl.and_then(|d| prop(Some(d), "note"))).unwrap_or_default();
            let base = slug(&name);
            let base = if base.is_empty() {
                format!("set-{}", i + 1)
            } else {
                base
            };
            let mut id = base.clone();
            let mut n = 2usize;
            while !used.insert(id.clone()) {
                id = format!("{base}-{n}");
                n += 1;
            }
            CreativeSet {
                id,
                name,
                ad,
                live,
                final_set,
                note,
                frames_by_cc,
            }
        })
        .collect()
}

fn resolve_app_icon(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    app_name: &str,
    cc: &str,
    primary: &str,
) -> Option<PathBuf> {
    if let Some(raw) = opt_string(get(s, "app.icon")) {
        let p = dir.join(raw);
        if ctx.is_file(&p) {
            return Some(p);
        }
    }
    if let Some(brand) = part_obj(s, "brand") {
        if let Some(icons) = brand.get(yaml_key("icons")).and_then(Value::as_sequence) {
            for input in icons {
                let file = if input.is_string() {
                    opt_string(Some(input))
                } else {
                    opt_string(prop(Some(input), "file"))
                };
                if let Some(f) = file {
                    if let Some(hit) = ctx
                        .scan_files(dir, Some(&Value::String(f)), true)
                        .into_iter()
                        .next()
                    {
                        return Some(hit);
                    }
                }
            }
        }
    }
    if let Some((meta_cc, meta)) = store_meta_with_fallback(ctx, dir, app_name, cc, primary) {
        if let Some(icon) = &meta.icon {
            let p = store_dir(dir)
                .join(slug(app_name))
                .join(&meta_cc)
                .join(icon);
            if ctx.is_file(&p) {
                return Some(p);
            }
        }
    }
    None
}

fn mock_icon_html(
    ctx: &BuildCache,
    out: &Path,
    icon: Option<&Path>,
    name: &str,
    big: bool,
) -> String {
    let cls = if big { "mk-ic big" } else { "mk-ic" };
    if let Some(file) = icon {
        let r = e(ctx.rel_media(out, file));
        format!("<div class=\"{cls}\"><img src=\"{r}\" loading=\"lazy\" alt=\"\"></div>")
    } else {
        let letter = name
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "A".into());
        format!("<div class=\"{cls}\">{}</div>", e(letter))
    }
}

fn mock_frames_html(
    ctx: &BuildCache,
    out: &Path,
    frames: &[MockFrame],
    alt_prefix: &str,
    limit: Option<usize>,
) -> String {
    let take_n = limit.unwrap_or(frames.len());
    let slice = &frames[..frames.len().min(take_n)];
    if slice.is_empty() {
        return "<div class=\"mk-empty\">No screenshots yet</div>".into();
    }
    slice
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let r = e(ctx.rel_media(out, &f.file));
            let alt = e(format!("{alt_prefix} {}", idx + 1));
            if let Some((si, total)) = f.slice {
                format!(
                    "<a class=\"mk-slice\" href=\"{r}\" target=\"_blank\" style=\"--n:{total};--i:{si}\"><img src=\"{r}\" loading=\"lazy\" alt=\"{alt}\"></a>"
                )
            } else {
                format!(
                    "<a href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"{alt}\"></a>"
                )
            }
        })
        .join("")
}

fn country_name(cc: &str) -> &'static str {
    match cc.to_ascii_uppercase().as_str() {
        "US" => "United States",
        "GB" => "United Kingdom",
        "DE" => "Germany",
        "AT" => "Austria",
        "CH" => "Switzerland",
        "FR" => "France",
        "BE" => "Belgium",
        "ES" => "Spain",
        "PT" => "Portugal",
        "IT" => "Italy",
        "NL" => "Netherlands",
        "SE" => "Sweden",
        "DK" => "Denmark",
        "NO" => "Norway",
        "FI" => "Finland",
        "CZ" => "Czechia",
        "PL" => "Poland",
        "UA" => "Ukraine",
        "GR" => "Greece",
        "TR" => "Turkey",
        "IL" => "Israel",
        "IE" => "Ireland",
        "CA" => "Canada",
        "AU" => "Australia",
        "NZ" => "New Zealand",
        "MY" => "Malaysia",
        "SG" => "Singapore",
        "BR" => "Brazil",
        "MX" => "Mexico",
        "CN" => "China",
        "TW" => "Taiwan",
        "HK" => "Hong Kong",
        "JP" => "Japan",
        "KR" => "South Korea",
        "VN" => "Vietnam",
        "TH" => "Thailand",
        "IN" => "India",
        "ID" => "Indonesia",
        "RU" => "Russia",
        _ => "",
    }
}

fn query_for(s: &Spec, cc: &str, fallback: &str) -> String {
    let kw = get(s, "app.keywords");
    let picked = match kw.and_then(Value::as_mapping) {
        Some(m) => m
            .iter()
            .find(|(k, _)| value_string(k).eq_ignore_ascii_case(cc))
            .map(|(_, v)| string_list(Some(v)))
            .unwrap_or_default(),
        None => string_list(kw),
    };
    picked
        .into_iter()
        .find(|x| !x.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

struct Mock<'a> {
    app_name: String,
    subtitle: String,
    category: String,
    you: bool,
    comps: Vec<&'a Value>,
    primary: String,
}

fn search_competitors<'a>(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    m: &Mock<'a>,
    cc: &str,
) -> Vec<&'a Value> {
    let name = |c: &Value| opt_string(prop(Some(c), "name")).unwrap_or_default();
    let listed = string_list(get(s, "app.store.search"));
    let mut picked: Vec<&Value> = if listed.is_empty() {
        let mut v = m.comps.clone();
        v.sort_by_key(|c| {
            std::cmp::Reverse(
                store_meta_with_fallback(ctx, dir, &name(c), cc, &m.primary)
                    .and_then(|(_, x)| x.ratings)
                    .unwrap_or(0),
            )
        });
        v
    } else {
        listed
            .iter()
            .filter_map(|n| {
                m.comps
                    .iter()
                    .copied()
                    .find(|c| name(c).eq_ignore_ascii_case(n))
            })
            .collect()
    };
    picked.retain(|c| !ctx.store_not_sold(dir, &name(c), cc));
    picked.truncate(MAX_MOCK_COMPETITORS);
    picked
}

fn comp_rows_html(
    ctx: &BuildCache,
    dir: &Path,
    out: &Path,
    search_comps: &[&Value],
    cc: &str,
    primary: &str,
) -> String {
    search_comps
        .iter()
        .map(|c| {
            let cname = opt_string(prop(Some(c), "name")).unwrap_or_default();
            let meta_pair = store_meta_with_fallback(ctx, dir, &cname, cc, primary);
            let title = meta_pair
                .as_ref()
                .map(|(_, x)| x.name.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(cname.as_str());
            let sub = meta_pair
                .as_ref()
                .and_then(|(_, x)| x.genre.as_deref().or(x.seller.as_deref()))
                .unwrap_or("");
            let icon_path = meta_pair.as_ref().and_then(|(mcc, x)| {
                x.icon
                    .as_ref()
                    .map(|ic| store_dir(dir).join(slug(&cname)).join(mcc).join(ic))
                    .filter(|p| ctx.is_file(p))
            });
            let shots = expand_slices(
                competitor_store_screenshots(ctx, c, dir, &cname, cc, primary),
                1,
            );
            format!(
                "<div class=\"mk-row mk-comp\"><div class=\"mk-app\">{}<div class=\"mk-tx\"><b>{}</b><span>{}</span></div><div><div class=\"mk-get\">GET</div></div></div><div class=\"mk-shots\">{}</div></div>",
                mock_icon_html(ctx, out, icon_path.as_deref(), title, false),
                e(title),
                e(sub),
                mock_frames_html(ctx, out, &shots, title, Some(3)),
            )
        })
        .join("")
}

#[allow(clippy::too_many_arguments)]
fn store_phones(
    ctx: &BuildCache,
    out: &Path,
    m: &Mock,
    cc: &str,
    st: &CreativeSet,
    query: &str,
    display_name: &str,
    genre: &str,
    app_icon: Option<&Path>,
    comp_rows: &str,
) -> String {
    let frames = st.frames_by_cc.get(cc).map(Vec::as_slice).unwrap_or(&[]);
    let own_row = if m.you {
        format!(
            "<div class=\"mk-row mk-you{}\"><div class=\"mk-app\">{}<div class=\"mk-tx\"><b>{}</b><span>{}</span></div><div><div class=\"mk-get\">GET</div>{}</div></div><div class=\"mk-shots\">{}</div></div>",
            if st.ad { " ad" } else { "" },
            mock_icon_html(ctx, out, app_icon, display_name, false),
            e(display_name),
            e(&m.subtitle),
            if st.ad { "<div class=\"mk-adt\">Ad</div>" } else { "" },
            mock_frames_html(ctx, out, frames, display_name, Some(3)),
        )
    } else {
        String::new()
    };
    let product = if m.you {
        format!(
            "<div class=\"dev mk-product\"><div class=\"mk-notch\"></div><div class=\"mk-top\">Product page</div><div class=\"mk-body\"><div class=\"mk-pp\"><div class=\"mk-hd\">{}<div><b>{}</b><span>{}</span><div class=\"mk-get\">GET</div></div></div><div class=\"mk-pv\">Preview</div><div class=\"mk-strip\">{}</div><div class=\"mk-more\">{}</div></div></div></div>",
            mock_icon_html(ctx, out, app_icon, display_name, true),
            e(display_name),
            e(&m.subtitle),
            mock_frames_html(ctx, out, frames, display_name, None),
            e(genre),
        )
    } else {
        String::new()
    };
    format!(
        "<div class=\"mk\"><div class=\"dev mk-search\"><div class=\"mk-notch\"></div><div class=\"mk-top\">Search · {}</div><div class=\"mk-body\">{own_row}{comp_rows}</div></div>{product}</div>",
        e(query)
    )
}

fn pano_html(ctx: &BuildCache, out: &Path, frames: &[MockFrame], alt: &str) -> String {
    let mut seen: Vec<&Path> = Vec::new();
    let imgs = frames
        .iter()
        .filter(|f| {
            let new = !seen.contains(&f.file.as_path());
            if new {
                seen.push(&f.file);
            }
            new
        })
        .map(|f| {
            let r = e(ctx.rel_media(out, &f.file));
            format!("<a href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"{}\"></a>", e(alt))
        })
        .join("");
    if imgs.is_empty() {
        "<p class=\"none\">No frames yet.</p>".into()
    } else {
        format!("<div class=\"pano\">{imgs}</div>")
    }
}

fn sets_board(
    ctx: &BuildCache,
    out: &Path,
    sets: &[CreativeSet],
    top: usize,
    current: Option<usize>,
    primary: &str,
) -> String {
    let primary_upper = primary.to_uppercase();
    let card = |i: usize, st: &CreativeSet| {
        let frames = st
            .frames_by_cc
            .get(primary)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let cmp_id = format!("{primary}-{}", st.id);
        let label = format!("{primary_upper} · {}", st.name);
        let cur_tag = if Some(i) == current {
            "<span class=\"tag cur\">current</span>"
        } else {
            ""
        };
        let action = format!(
            "<button type=\"button\" class=\"cmpb\" data-cmp=\"{}\" aria-pressed=\"false\" aria-label=\"Compare {}\">+ Compare</button>",
            e(&cmp_id),
            e(&label)
        );
        format!(
            "<div class=\"c{}\" data-set=\"{}\"><div class=\"cap\"><h3>{}</h3>{}{cur_tag}{action}</div>{}{}</div>",
            if i == top { " top" } else { "" },
            e(&st.id),
            e(&st.name),
            if st.ad { "<span class=\"tag\">ad</span>" } else { "" },
            if st.note.is_empty() { String::new() } else { format!("<p class=\"n\">{}</p>", e(&st.note)) },
            pano_html(ctx, out, frames, &st.name),
        )
    };
    let mut html = card(top, &sets[top]);
    for (i, st) in sets.iter().enumerate().filter(|(i, _)| *i != top) {
        html.push_str(&card(i, st));
    }
    format!("<div class=\"strip1\">{html}</div>")
}

fn compare_part(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    store_sets: &[PanelSet],
) -> (String, String) {
    let cs = get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    let you = if get(s, "app").is_some() {
        let mut y = Mapping::new();
        if let Some(v) = get(s, "app.name") {
            y.insert(yaml_key("name"), v.clone());
        } else {
            y.insert(yaml_key("name"), Value::String("Your app".into()));
        }
        if let Some(v) = get(s, "app.app_store_id") {
            y.insert(yaml_key("app_store_id"), v.clone());
        }
        if let Some(v) = get(s, "market.price_points") {
            y.insert(yaml_key("prices"), v.clone());
        }
        Some(Value::Mapping(y))
    } else {
        None
    };
    let listed_you = you
        .as_ref()
        .filter(|y| !not_on_store(y) && opt_string(prop(Some(y), "app_store_id")).is_some());
    let mut all = Vec::new();
    if let Some(y) = listed_you {
        all.push(y.clone());
    }
    all.extend(cs.clone());
    let mut glance = Vec::new();
    if let Some(y) = &you {
        glance.push(y.clone());
    }
    glance.extend(cs.clone());
    let ccs = countries(s);
    let primary = ccs[0].clone();
    let rows = glance
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let is_you = i == 0 && you.is_some();
            let name = opt_string(prop(Some(c), "name")).unwrap_or_else(|| "Your app".into());
            let st = if not_on_store(c) { None } else { ctx.store_meta(dir, &name, &primary) };
            let icon = st.as_ref().and_then(|x| x.icon.as_ref()).map(|icon| {
                format!("<img class=\"icon\" src=\"{}\" loading=\"lazy\" alt=\"\">", e(url(&format!("../store/{}/{primary}/{icon}", slug(&name)))))
            }).unwrap_or_default();
            let rating = st.as_ref().and_then(|x| x.rating).map(|r| format!("{r:.1} ★<br><span class=\"note\">{} ratings</span>", st.as_ref().and_then(|x| x.ratings).unwrap_or(0))).unwrap_or_default();
            let name_html = st.as_ref().and_then(|x| x.url.as_ref()).map(|u| format!("<a href=\"{}\" target=\"_blank\">{}</a>", e(u), e(&name))).unwrap_or_else(|| e(&name));
            let about = if is_you { opt_string(get(s, "app.pitch")) } else { st.as_ref().and_then(|x| x.description.as_ref()).and_then(|d| d.lines().next()).map(|x| x.chars().take(200).collect()) };
            format!(
                "<tr><td>{icon}</td><td><b>{name_html}</b>{}<br><span class=\"note\">{}</span>{}</td><td>{rating}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                if is_you { " (you)" } else { "" },
                e(st.as_ref().and_then(|x| x.seller.as_deref()).unwrap_or("")),
                about.map(|a| format!("<p class=\"note\">{}</p>", e(a))).unwrap_or_default(),
                e(st.as_ref().and_then(|x| x.price.as_deref()).unwrap_or("")),
                ul(prop(Some(c), "prices"), false),
                ul(prop(Some(c), "claims"), false)
            )
        })
        .join("");
    let category = opt_string(get(s, "market.category")).unwrap_or_default();
    let audience = opt_string(get(s, "market.audience")).unwrap_or_default();
    let country_names = string_list(get(s, "market.countries"));
    let summary_parts: Vec<String> = [
        (!category.is_empty()).then_some(category),
        (!country_names.is_empty()).then(|| country_names.join(", ")),
        (!audience.is_empty()).then_some(audience),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut country_nav = Vec::new();
    let mut sections = String::new();
    let app_name = opt_string(get(s, "app.name")).unwrap_or_else(|| "Your app".into());
    let mk = Mock {
        subtitle: opt_string(get(s, "app.subtitle"))
            .or_else(|| opt_string(get(s, "app.pitch")))
            .or_else(|| opt_string(get(s, "market.category")))
            .unwrap_or_default(),
        category: opt_string(get(s, "market.category")).unwrap_or_default(),
        you: you.is_some(),
        comps: cs
            .iter()
            .filter(|c| competitor_on_search(ctx, c, dir))
            .collect(),
        primary: primary.clone(),
        app_name: app_name.clone(),
    };
    let off_store: Vec<String> = cs
        .iter()
        .filter(|c| !competitor_on_search(ctx, c, dir))
        .filter_map(|c| opt_string(prop(Some(c), "name")))
        .filter(|n| !n.is_empty())
        .collect();
    let off_note = if off_store.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"n mk-off\">Not on the App Store: {}.</p>",
            e(off_store.join(", "))
        )
    };
    let sets = resolve_store_sets(ctx, s, dir, &app_name, &ccs, &primary);
    let current = sets.iter().position(|x| x.live);
    let top = sets.iter().position(|x| x.final_set).unwrap_or(0);
    sections.push_str(&format!(
        "<h2 class=\"g\" id=\"sets\">Creative sets</h2><p class=\"n\">Every set in <code>app.store.sets</code>, frames as one strip; <b>+ Compare</b> opens it in the side panel beside competitors.</p>{}",
        sets_board(ctx, out, &sets, top, current, &primary)
    ));
    let mut panel_sets: Vec<PanelSet> = Vec::new();
    let mut panel_countries = serde_json::Map::new();
    let mut comp_slugs: HashMap<String, String> = HashMap::new();
    let mut used_slugs: HashSet<String> = HashSet::from(["me".to_string()]);
    for c in &mk.comps {
        let cname = opt_string(prop(Some(c), "name")).unwrap_or_default();
        let key = cname.to_lowercase();
        if comp_slugs.contains_key(&key) {
            continue;
        }
        let base = slug(&cname);
        let base = if base.is_empty() || base == "me" {
            "app".to_string()
        } else {
            base
        };
        let mut s_id = base.clone();
        let mut n = 2usize;
        while !used_slugs.insert(s_id.clone()) {
            s_id = format!("{base}-{n}");
            n += 1;
        }
        comp_slugs.insert(key, s_id);
    }
    for cc in &ccs {
        let query = query_for(s, cc, &app_name);
        let name = country_name(cc);
        let cc_upper = cc.to_uppercase();
        let head = if name.is_empty() {
            format!("{cc_upper} — {query}")
        } else {
            format!("{cc_upper} · {name} — {query}")
        };
        let cc_search_comps = search_competitors(ctx, s, dir, &mk, cc);
        let app_meta = store_meta_with_fallback(ctx, dir, &mk.app_name, cc, &primary);
        let display_name = app_meta
            .as_ref()
            .map(|(_, x)| x.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(mk.app_name.as_str());
        let genre = app_meta
            .as_ref()
            .and_then(|(_, x)| x.genre.as_deref())
            .filter(|g| !g.is_empty())
            .unwrap_or(mk.category.as_str());
        let app_icon = resolve_app_icon(ctx, s, dir, &mk.app_name, cc, &primary);
        let comp_rows = comp_rows_html(ctx, dir, out, &cc_search_comps, cc, &primary);
        let mut cols = String::new();
        for (i, st) in sets.iter().enumerate() {
            let is_cur = Some(i) == current;
            let cmp_id = format!("{cc}-{}", st.id);
            let label = format!("{cc_upper} · {}", st.name);
            let frames = st.frames_by_cc.get(cc).cloned().unwrap_or_default();
            panel_sets.push(PanelSet {
                id: cmp_id.clone(),
                alias: (cc == &primary).then(|| st.id.clone()),
                label: label.clone(),
                cc: cc.clone(),
                ad: st.ad,
                frames,
            });
            cols.push_str(&format!(
                "<div class=\"c col{}\" data-col=\"{}\"><div class=\"cap\"><span class=\"tag {}\">{}</span><h3>{}</h3><button type=\"button\" class=\"cmpb\" data-cmp=\"{}\" aria-pressed=\"false\" aria-label=\"Compare {}\">+ Compare</button></div>{}</div>",
                if is_cur { " cur" } else { "" },
                e(&cmp_id),
                if is_cur { "cur" } else { "draft" },
                if is_cur { "current" } else { "draft" },
                e(&st.name),
                e(&cmp_id),
                e(&label),
                store_phones(
                    ctx,
                    out,
                    &mk,
                    cc,
                    st,
                    &query,
                    display_name,
                    genre,
                    app_icon.as_deref(),
                    &comp_rows,
                ),
            ));
        }
        let cc_comps: Vec<serde_json::Value> = cc_search_comps
            .into_iter()
            .map(|c| {
                let cname = opt_string(prop(Some(c), "name")).unwrap_or_default();
                let meta_pair = store_meta_with_fallback(ctx, dir, &cname, cc, &primary);
                let title = meta_pair
                    .as_ref()
                    .map(|(_, x)| x.name.as_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(cname.as_str());
                let sub = meta_pair
                    .as_ref()
                    .and_then(|(_, x)| x.genre.as_deref().or(x.seller.as_deref()))
                    .unwrap_or("");
                let icon_url = meta_pair
                    .as_ref()
                    .and_then(|(mcc, x)| {
                        x.icon
                            .as_ref()
                            .map(|ic| store_dir(dir).join(slug(&cname)).join(mcc).join(ic))
                            .filter(|p| ctx.is_file(p))
                    })
                    .map(|p| ctx.rel_media(out, &p));
                let shots: Vec<String> =
                    competitor_store_screenshots(ctx, c, dir, &cname, cc, &primary)
                        .into_iter()
                        .take(3)
                        .map(|p| ctx.rel_media(out, &p))
                        .collect();
                let cslug = comp_slugs
                    .get(&cname.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| slug(&cname));
                serde_json::json!({
                    "slug": cslug,
                    "name": title,
                    "sub": sub,
                    "icon": icon_url,
                    "letter": first_letter(title),
                    "shots": shots,
                })
            })
            .collect();
        panel_countries.insert(
            cc.clone(),
            serde_json::json!({
                "query": query,
                "comps": cc_comps,
            }),
        );
        let not_sold_here: Vec<String> = cs
            .iter()
            .filter(|c| !not_on_store(c))
            .filter_map(|c| opt_string(prop(Some(c), "name")))
            .filter(|n| !n.is_empty() && ctx.store_not_sold(dir, n, cc))
            .collect();
        let absence_note = if not_sold_here.is_empty() {
            String::new()
        } else {
            format!(
                "<p class=\"n mk-off\">Not sold in {}: {}.</p>",
                e(&cc_upper),
                e(not_sold_here.join(", "))
            )
        };
        sections.push_str(&format!(
            "<h2 class=\"g\" id=\"cc-{0}\" data-cc=\"{0}\">{1}</h2><div class=\"row2\" data-cc=\"{0}\">{cols}</div>{absence_note}{off_note}",
            e(cc),
            e(&head)
        ));
        country_nav.push((format!("cc-{cc}"), cc_upper));
    }
    panel_sets.extend(store_sets.iter().cloned());
    sections.push_str("<h2 class=\"g\" id=\"research\" data-shut>Research</h2>");
    sections.push_str(&filter(
        "country",
        "Country",
        &ccs.iter()
            .map(|c| (c.clone(), c.to_uppercase()))
            .collect::<Vec<_>>(),
        &primary,
    ));
    sections.push_str("<h3 class=\"rs\" id=\"glance\">At a glance</h3><div class=\"tbl-wrap\"><table><tr><th></th><th>App</th><th>Rating</th><th>Store price</th><th>Prices seen</th><th>Claims</th></tr>");
    sections.push_str(&rows);
    sections.push_str("</table></div>");
    sections.push_str(&format!("<h3 class=\"rs\" id=\"store\">Store screenshots</h3><p class=\"note\">The App Store listing in {}, from <code>appbook fetch</code> (first {MAX_STORE_SCREENSHOTS} per product); the table above reads {}.</p>", e(ccs.iter().map(|c| c.to_uppercase()).collect::<Vec<_>>().join(", ")), e(primary.to_uppercase())));
    for (i, c) in glance.iter().enumerate() {
        let is_you = i == 0 && you.is_some();
        let name = opt_string(prop(Some(c), "name")).unwrap_or_else(|| "Your app".into());
        let heading_name = if is_you {
            format!("{name} (you)")
        } else {
            name.clone()
        };
        let off_store =
            not_on_store(c) || (is_you && opt_string(prop(Some(c), "app_store_id")).is_none());
        if off_store {
            sections.push_str(&format!(
                "<div class=\"row\"><h3>{}</h3><p class=\"none\">Not on the App Store.</p></div>",
                e(&heading_name)
            ));
        } else {
            for cc in &ccs {
                let meta = ctx.store_meta(dir, &name, cc);
                let files = meta
                    .as_ref()
                    .map(|m| {
                        m.screenshots
                            .iter()
                            .take(MAX_STORE_SCREENSHOTS)
                            .map(|f| store_dir(dir).join(slug(&name)).join(cc).join(f))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let content = if meta.as_ref().map(|m| m.is_not_sold()).unwrap_or(false) {
                    format!(
                        "<p class=\"none\">Not sold in {}.</p>",
                        e(cc.to_uppercase())
                    )
                } else if files.is_empty() {
                    "<p class=\"none\">None yet.</p>".into()
                } else {
                    strip(ctx, &files, out, &format!("{name}: store {cc}"))
                };
                sections.push_str(&format!(
                    "<div class=\"row\" data-country=\"{}\"><h3>{}{}</h3>{}</div>",
                    e(cc),
                    e(&heading_name),
                    if ccs.len() > 1 {
                        format!(" · {}", e(cc.to_uppercase()))
                    } else {
                        String::new()
                    },
                    content
                ));
            }
        }
    }
    sections.push_str("<h3 class=\"rs\" id=\"reviews\">Reviews</h3><p class=\"note\">The latest App Store reviews, from <code>appbook fetch</code>: the lowest-rated and the five-star ones, as written.</p>");
    for c in &all {
        let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
        if not_on_store(c) {
            sections.push_str(&format!(
                "<div class=\"row\"><h3>{}</h3><p class=\"none\">Not on the App Store.</p></div>",
                e(name)
            ));
        } else {
            for cc in &ccs {
                sections.push_str(&format!(
                    "<div class=\"row\" data-country=\"{}\"><h3>{}{}</h3>{}</div>",
                    e(cc),
                    e(&name),
                    if ccs.len() > 1 {
                        format!(" · {}", e(cc.to_uppercase()))
                    } else {
                        String::new()
                    },
                    if ctx.store_not_sold(dir, &name, cc) {
                        format!(
                            "<p class=\"none\">Not sold in {}.</p>",
                            e(cc.to_uppercase())
                        )
                    } else {
                        review_block(ctx.reviews(dir, &name, cc).as_deref())
                    }
                ));
            }
        }
    }
    sections.push_str("<h3 class=\"rs\" id=\"creatives\">Creatives</h3><p class=\"note\">Ads you saved in <code>creatives/&lt;app&gt;/</code>, the ad libraries' own links from appbook.yaml, and a public Meta Ad Library search by name per country.</p>");
    for c in &cs {
        sections.push_str(&creatives_row(ctx, c, &ccs, dir, out));
    }
    sections.push_str("<h3 class=\"rs\" id=\"landing-desktop\">Landing, desktop (1280 px)</h3><p class=\"note\">Above-the-fold desktop landing heroes side by side, from <code>appbook thumbs</code>; click any card or <code>open</code> for the full capture.</p>");
    sections.push_str(&landing_compare_row(
        ctx,
        s,
        dir,
        out,
        you.as_ref(),
        &cs,
        1280,
    ));
    sections.push_str("<h3 class=\"rs\" id=\"landing-mobile\">Landing, mobile (390 px)</h3><p class=\"note\">Above-the-fold mobile landing heroes side by side, from <code>appbook thumbs</code>; click any card or <code>open</code> for the full capture.</p>");
    sections.push_str(&landing_compare_row(
        ctx,
        s,
        dir,
        out,
        you.as_ref(),
        &cs,
        390,
    ));
    let ts = topics(&cs);
    for t in &ts {
        sections.push_str(&format!("<h3 class=\"rs\" id=\"t-{}\">{}</h3><p class=\"note\">Your own captures, from <code>captures</code> in appbook.yaml.</p>", e(slug(t)), e(t)));
        for c in &all {
            let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
            let files = captures(ctx, c, t, dir);
            sections.push_str(&format!(
                "<div class=\"row\"><h3>{}</h3>{}</div>",
                e(&name),
                if files.is_empty() {
                    "<p class=\"none\">None yet.</p>".into()
                } else {
                    strip(ctx, &files, out, &format!("{name}: {t}"))
                }
            ));
        }
    }
    sections.push_str("<h3 class=\"rs\" id=\"sources\">Where this comes from</h3><p class=\"note\">The WHERE answers in appbook.yaml, by kind.</p>");
    for c in &all {
        let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
        sections.push_str(&format!(
            "<div class=\"row\"><h3>{}</h3>{}</div>",
            e(&name),
            {
                let x = sources_html(c);
                if x.is_empty() {
                    "<p class=\"none\">None yet.</p>".into()
                } else {
                    x
                }
            }
        ));
    }
    let mut nav: Vec<(String, String)> = vec![("sets".into(), "Creative sets".into())];
    nav.extend(country_nav);
    nav.push(("research".into(), "Research".into()));
    let nav_html = format!(
        "<div class=\"nav\">{}</div>",
        nav.iter()
            .map(|(id, label)| format!("<a href=\"#{}\">{}</a>", e(id), e(label)))
            .join("")
    );
    let mut card_warnings = Vec::new();
    let mut cards_by_slug: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
    let mut card_comps: Vec<serde_json::Value> = Vec::new();
    let mut card_comp_seen: HashSet<String> = HashSet::new();
    let mut has_store_cards = false;
    let own_cards = parse_store_cards_list(
        ctx,
        dir,
        Some(out),
        "app.store.cards",
        get(s, "app.store.cards"),
        &mut card_warnings,
    );
    if !own_cards.is_empty() {
        has_store_cards = true;
        if mk.you {
            cards_by_slug.insert(
                "me".to_string(),
                own_cards.iter().map(StoreCard::to_json).collect(),
            );
        }
    }
    for (i, c) in cs.iter().enumerate() {
        let cname_opt = opt_trimmed(prop(Some(c), "name"));
        let owner = match &cname_opt {
            Some(name) => format!("{name} store_cards"),
            None => format!("competitors.{i}.store_cards"),
        };
        let cards = parse_store_cards_list(
            ctx,
            dir,
            Some(out),
            &owner,
            prop(Some(c), "store_cards"),
            &mut card_warnings,
        );
        if !cards.is_empty() {
            has_store_cards = true;
            let cname = cname_opt.unwrap_or_else(|| format!("Competitor {}", i + 1));
            let key = cname.to_lowercase();
            let cslug = if let Some(existing) = comp_slugs.get(&key) {
                existing.clone()
            } else {
                let base = slug(&cname);
                let base = if base.is_empty() || base == "me" {
                    "app".to_string()
                } else {
                    base
                };
                let mut s_id = base.clone();
                let mut n = 2usize;
                while !used_slugs.insert(s_id.clone()) {
                    s_id = format!("{base}-{n}");
                    n += 1;
                }
                comp_slugs.insert(key, s_id.clone());
                s_id
            };
            cards_by_slug
                .entry(cslug.clone())
                .or_default()
                .extend(cards.iter().map(StoreCard::to_json));
            if card_comp_seen.insert(cslug.clone()) {
                let meta_pair = if not_on_store(c) {
                    None
                } else {
                    store_meta_with_fallback(ctx, dir, &cname, &primary, &primary).or_else(|| {
                        ccs.iter().find_map(|cc| {
                            ctx.store_meta(dir, &cname, cc)
                                .filter(|m| !m.is_not_sold())
                                .map(|m| (cc.clone(), m))
                        })
                    })
                };
                let title = meta_pair
                    .as_ref()
                    .map(|(_, x)| x.name.as_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(cname.as_str());
                let sub = meta_pair
                    .as_ref()
                    .and_then(|(_, x)| x.genre.as_deref().or(x.seller.as_deref()))
                    .unwrap_or("");
                let icon_url = meta_pair
                    .as_ref()
                    .and_then(|(mcc, x)| {
                        x.icon
                            .as_ref()
                            .map(|ic| store_dir(dir).join(slug(&cname)).join(mcc).join(ic))
                            .filter(|p| ctx.is_file(p))
                    })
                    .map(|p| ctx.rel_media(out, &p));
                card_comps.push(serde_json::json!({
                    "slug": cslug,
                    "name": title,
                    "sub": sub,
                    "icon": icon_url,
                    "letter": first_letter(title),
                }));
            }
        }
    }
    let mut head_notes = String::new();
    if !summary_parts.is_empty() {
        head_notes.push_str(&format!(
            "<p class=\"note\">{}</p>",
            e(summary_parts.join(" · "))
        ));
    }
    if let Some(warning) = thin_competitor_warning_with_ctx(ctx, s, dir) {
        head_notes.push_str(&format!("<p class=\"note thin\">{}</p>", e(warning)));
    }
    for warning in &card_warnings {
        head_notes.push_str(&format!("<p class=\"note warn\">{}</p>", e(warning)));
    }
    let app_json = if mk.you {
        let app_meta = store_meta_with_fallback(ctx, dir, &mk.app_name, &primary, &primary);
        let display_name = app_meta
            .as_ref()
            .map(|(_, x)| x.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(mk.app_name.as_str());
        let app_icon = resolve_app_icon(ctx, s, dir, &mk.app_name, &primary, &primary)
            .map(|p| ctx.rel_media(out, &p));
        serde_json::json!({
            "slug": "me",
            "name": display_name,
            "sub": mk.subtitle,
            "icon": app_icon,
            "letter": first_letter(display_name),
        })
    } else {
        serde_json::Value::Null
    };
    let sets_json: Vec<serde_json::Value> = panel_sets
        .iter()
        .map(|ps| {
            let frames: Vec<serde_json::Value> = ps
                .frames
                .iter()
                .take(3)
                .map(|f| {
                    let src = ctx.rel_media(out, &f.file);
                    if let Some((si, total)) = f.slice {
                        serde_json::json!({ "src": src, "slice": [si, total] })
                    } else {
                        serde_json::json!({ "src": src })
                    }
                })
                .collect();
            let mut m = serde_json::Map::new();
            m.insert("id".into(), serde_json::json!(ps.id));
            if let Some(alias) = &ps.alias {
                m.insert("alias".into(), serde_json::json!(alias));
            }
            m.insert("label".into(), serde_json::json!(ps.label));
            m.insert("cc".into(), serde_json::json!(ps.cc));
            m.insert("ad".into(), serde_json::json!(ps.ad));
            m.insert("frames".into(), serde_json::Value::Array(frames));
            serde_json::Value::Object(m)
        })
        .collect();
    let mut cmp_obj = serde_json::Map::new();
    cmp_obj.insert("primary".into(), serde_json::json!(primary));
    cmp_obj.insert("app".into(), app_json);
    cmp_obj.insert(
        "countries".into(),
        serde_json::Value::Object(panel_countries),
    );
    cmp_obj.insert("sets".into(), serde_json::Value::Array(sets_json));
    if has_store_cards {
        let country_names_map: serde_json::Map<String, serde_json::Value> = ccs
            .iter()
            .filter_map(|cc| {
                let n = country_name(cc);
                (!n.is_empty()).then(|| (cc.clone(), serde_json::json!(n)))
            })
            .collect();
        cmp_obj.insert(
            "country_names".into(),
            serde_json::Value::Object(country_names_map),
        );
        cmp_obj.insert("card_comps".into(), serde_json::Value::Array(card_comps));
        let cards_map: serde_json::Map<String, serde_json::Value> = cards_by_slug
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::Array(v)))
            .collect();
        cmp_obj.insert("cards".into(), serde_json::Value::Object(cards_map));
    }
    let cmp_json = serde_json::Value::Object(cmp_obj)
        .to_string()
        .replace('<', "\\u003c");
    (format!("{nav_html}{head_notes}{sections}"), cmp_json)
}

pub fn compare_book(s: &Spec, _dir: &Path) -> String {
    let app = opt_string(get(s, "app.name")).unwrap_or_else(|| "App".into());
    if has_competitors(s) {
        let keys = if has_any_store_cards(s) {
            "[\"cmp\",\"order\",\"hide\",\"w\",\"view\"]"
        } else {
            "[\"cmp\",\"order\",\"hide\",\"w\"]"
        };
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}: compare</title><script>(function(){{var h=location.hash.slice(1),t=\"design.html#part=compare\";if(h){{if(h.indexOf(\"=\")>=0){{var p=new URLSearchParams(h),k={keys};for(var i=0;i<k.length;i++){{var v=p.get(k[i]);if(v!==null)t+=\"&\"+k[i]+\"=\"+encodeURIComponent(v).replace(/%2C/g,\",\")}}}}else{{t=\"design.html#\"+h}}}}location.replace(t)}})()</script><noscript><meta http-equiv=\"refresh\" content=\"0;url=design.html#part=compare\"></noscript></head><body><p>Compare is now part of the design book: <a href=\"design.html#part=compare\">open Compare in design.html</a>.</p></body></html>\n",
            e(&app)
        )
    } else {
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}: compare</title><script>location.replace(\"design.html\")</script><noscript><meta http-equiv=\"refresh\" content=\"0;url=design.html\"></noscript></head><body><p>No competitors in appbook.yaml. <a href=\"design.html\">Open design.html</a>.</p></body></html>\n",
            e(&app)
        )
    }
}

// ── the six-part design book ───────────────────────────────────────────────────────────────────────────────

/// The characters a hand-written title spells as `&name;`. A name that is not here stays as it was written.
const ENTITIES: &str = "amp & lt < gt > quot \" apos ' middot · bull • ndash – mdash — hellip … lsquo ‘ rsquo ’ \
    sbquo ‚ ldquo “ rdquo ” bdquo „ laquo « raquo » rarr → larr ← times × deg ° copy © reg ® trade ™ euro € pound £ \
    auml ä ouml ö uuml ü Auml Ä Ouml Ö Uuml Ü szlig ß eacute é egrave è ecirc ê agrave à acirc â ccedil ç ntilde ñ \
    aacute á iacute í oacute ó uacute ú";

/// The text of a piece of HTML that holds no tags: entities read once, white space as one space.
fn html_text(raw: &str) -> Option<String> {
    let text = HTML_ENTITY_RE
        .replace_all(raw, |m: &regex::Captures| {
            let code = match (m.get(1), m.get(2)) {
                (Some(n), _) => n.as_str().parse().ok(),
                (_, Some(n)) => u32::from_str_radix(n.as_str(), 16).ok(),
                _ => None,
            };
            let name = m.get(3).map(|n| n.as_str());
            let mut known = ENTITIES.split_whitespace();
            if name == Some("nbsp") || code == Some(0xa0) {
                " ".to_string()
            } else if let Some(c) = code.and_then(char::from_u32) {
                c.to_string()
            } else if let Some(c) = name.and_then(|n| {
                known.find(|word| *word == n)?;
                known.next()
            }) {
                c.to_string()
            } else {
                m[0].to_string()
            }
        })
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(text).filter(|t| !t.is_empty())
}

/// `title` without the app's name at its end, which counts as the app's only behind a separator: `Goal | Meal`, not
/// `PreMeal`, not `Order a Meal`. None when nothing else is left.
const NAME_SEPARATORS: [char; 7] = ['|', '-', '–', '—', '·', '•', ':'];

fn app_name_at_end(title: &str, app: &str) -> Option<String> {
    let before = title.strip_suffix(app)?;
    let own = before.trim_end();
    if own.is_empty() {
        return Some(String::new());
    }
    let bare = own.trim_end_matches(NAME_SEPARATORS);
    // a hyphen with no space on either side joins one word
    let apart = own.ends_with('|') || own.len() < before.len() || bare.ends_with(' ');
    if bare.len() == own.len() || !apart {
        return None;
    }
    Some(bare.trim_end().to_string())
}

fn app_name_at_start(title: &str, app: &str) -> Option<String> {
    let after = title.strip_prefix(app)?;
    let rest = after.trim_start();
    if rest.is_empty() {
        return Some(String::new());
    }
    let bare = rest.trim_start_matches(NAME_SEPARATORS);
    let apart = rest.starts_with('|') || rest.len() < after.len() || bare.starts_with(' ');
    if bare.len() == rest.len() || !apart {
        return None;
    }
    Some(bare.trim_start().to_string())
}

fn without_app_name(title: &str, app: &str) -> Option<String> {
    if app.is_empty() {
        return Some(title.to_string());
    }
    let mut t = title.to_string();
    if let Some(stripped) = app_name_at_start(title, app) {
        t = stripped;
    }
    if let Some(stripped) = app_name_at_end(&t, app) {
        t = stripped;
    }
    if t == title {
        return Some(title.to_string());
    }
    Some(t).filter(|x| !x.is_empty())
}

/// What a board says about itself: its `<title>` without the app's name, and its `<meta name="description">`. Only the
/// head is asked, which ends at the first tag that cannot stand in it: `<body>` may be missing, and an icon in the page
/// has a `<title>` too.
fn board_says(file: &Path, app: &str) -> (Option<String>, Option<String>) {
    board_says_html(&fs::read_to_string(file).unwrap_or_default(), app)
}

fn board_says_html(html: &str, app: &str) -> (Option<String>, Option<String>) {
    let attr = |tag: &str, re: &Regex| {
        let found = re.captures(tag)?;
        let value = found.iter().skip(1).flatten().next()?;
        html_text(value.as_str())
    };
    let (mut title, mut note) = (None, None);
    for m in BOARD_HEAD_RE.captures_iter(html) {
        if let Some(t) = m.get(1) {
            title = title.or_else(|| html_text(t.as_str()));
        } else if let Some(tag) = m.get(2) {
            let named = attr(tag.as_str(), &META_NAME_ATTR_RE);
            if note.is_none() && named.is_some_and(|n| n.eq_ignore_ascii_case("description")) {
                note = attr(tag.as_str(), &META_CONTENT_ATTR_RE);
            }
        } else if let Some(tag) = m.get(3) {
            let inside = ["html", "head", "link", "base", "noscript", "template"];
            if !inside.contains(&tag.as_str().to_lowercase().as_str()) {
                break;
            }
        }
    }
    (title.and_then(|t| without_app_name(&t, app)), note)
}

fn titleize(s: &str) -> String {
    let mut x = HTML_EXT_RE.replace(s, "").to_string();
    x = LEADING_NUM_RE.replace(&x, "").to_string();
    x = x.replace(['-', '_'], " ");
    let x = x.trim();
    if x.eq_ignore_ascii_case("index") {
        return "Home".into();
    }
    let mut out = String::new();
    for word in x.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        s.to_string()
    } else {
        out
    }
}

fn file_slug(s: &str) -> String {
    slug(s).trim_matches('-').to_string()
}
fn first_locale(s: &Spec) -> String {
    string_list(get(s, "market.locales"))
        .first()
        .cloned()
        .unwrap_or_else(|| "en".into())
}

fn fig(cls: &str, l: &str, k: &str, kinds: &[&str], key: &str, inner: String) -> String {
    format!(
        "<figure class=\"{}\" data-l=\"{}\" data-k=\"{}\" data-kinds=\"{}\" data-key=\"{}\">{inner}</figure>",
        e(cls),
        e(l),
        e(k),
        e(kinds.join(" ")),
        e(key)
    )
}

/// Every board of the book, by file name: whether a capture is a board's own depends on who else has that name.
struct Names {
    dir: PathBuf,
    locales: Vec<String>,
    spellings: Rc<LocaleSpellings>,
    boards: HashMap<String, Vec<BoardEntry>>,
    logical_boards: HashMap<(Option<String>, String), Vec<BoardEntry>>,
    board_names: HashSet<String>,
    board_rest_names: HashSet<String>,
}

impl Names {
    fn new(ctx: &BuildCache, s: &Spec, dir: &Path) -> Rc<Self> {
        let locales = string_list(get(s, "market.locales"));
        let spellings = ctx.locale_spellings(&locales);
        let mut names = Names {
            dir: dir.to_path_buf(),
            locales,
            spellings,
            boards: HashMap::new(),
            logical_boards: HashMap::new(),
            board_names: HashSet::new(),
            board_rest_names: HashSet::new(),
        };
        for b in boards_with_ctx(ctx, s, dir) {
            let at = names.folders(ctx, &b.file);
            let language = names.language(ctx, &b.file);
            let logical = logical_key(ctx, dir, &b.file, &names.locales);
            let logical_stem = logical
                .rsplit('/')
                .next()
                .unwrap_or(&logical)
                .to_lowercase();
            let raw_stem = norm_stem(&b.file);
            names.board_names.insert(raw_stem.clone());
            names.board_rest_names.insert(raw_stem.clone());
            let widthless = strip_width(&b.file);
            names.board_names.insert(widthless.clone());
            names.board_rest_names.insert(widthless);
            if let Some(file_name) = b.file.file_name().and_then(|x| x.to_str()) {
                let file_name = file_name.to_lowercase();
                names.board_names.insert(file_name.clone());
                names.board_rest_names.insert(file_name);
            }
            names.board_rest_names.insert(logical_stem.clone());
            let entry = (at, b.file, b.w, language, logical_stem);
            names
                .logical_boards
                .entry((entry.3.clone(), entry.4.clone()))
                .or_default()
                .push(entry.clone());
            let known = names.boards.entry(raw_stem).or_default();
            known.push(entry);
        }
        Rc::new(names)
    }

    /// The folders of a file as the project sees them: where the project itself lies says nothing.
    fn folders(&self, ctx: &BuildCache, file: &Path) -> Vec<String> {
        let path = ctx.rel(&self.dir, file).replace('\\', "/").to_lowercase();
        let mut folders: Vec<_> = visible_path_parts(&path)
            .into_iter()
            .map(|(_, f)| String::from(f))
            .collect();
        folders.pop();
        folders
    }

    /// The declared language of a path by the one rule boards and captures share; an unmarked path is the default.
    fn language(&self, ctx: &BuildCache, file: &Path) -> Option<String> {
        path_language(ctx, &self.dir, file, &self.locales)
            .locale
            .or_else(|| self.locales.first().cloned())
    }

    /// How well a capture's folders fit a board's, the better the greater: the board's folders found in the capture's path
    /// in the same order, the nearest counting most, then how few are not found.
    fn fit(at: &[String], capture: &[String]) -> Option<(Vec<bool>, Reverse<usize>)> {
        let mut left = capture;
        let mut found: Vec<bool> = at
            .iter()
            .rev()
            .map(|f| match left.iter().rposition(|c| c == f) {
                Some(i) => {
                    left = &left[..i];
                    true
                }
                None => false,
            })
            .collect();
        let missing = found.iter().filter(|x| !**x).count();
        found.truncate(found.iter().rposition(|x| *x).map_or(0, |i| i + 1));
        Some((found, Reverse(missing)))
    }
}

#[derive(Clone)]
struct CaptureEntry {
    folders: Vec<String>,
    file: PathBuf,
    ext_rank: usize,
    rebuilt: bool,
}

fn capture_name_rank(capture: &Path, board: &Path) -> usize {
    let capture = strip_width(capture);
    let file_name = board
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_lowercase();
    usize::from(capture != norm_stem(board) && capture != file_name)
}

fn capture_extension_rank(file: &Path) -> usize {
    match file
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => 0,
        "png" => 1,
        "webp" => 2,
        _ => 3,
    }
}

/// The captures a person already has, by language and file name. `<board>-<width>.jpg` is the capture of that board and
/// of no other (`home-dark-390.jpg` is not `home`), its language is its own, and its folders settle which of several is meant.
struct Captures {
    by_name: CaptureMap,
    names: Rc<Names>,
}

impl Captures {
    fn new(ctx: &BuildCache, files: Vec<PathBuf>, names: &Rc<Names>) -> Self {
        let mut by_name = CaptureMap::new();
        for f in files {
            let (probe, logical) = capture_probe_for_boards(&f, names);
            let original = strip_width(&f);
            let mut aliases = vec![(original.clone(), false)];
            if logical != original {
                aliases.push((logical, true));
            }
            let language = path_language(ctx, &names.dir, &probe, &names.locales)
                .locale
                .or_else(|| names.locales.first().cloned());
            let width = file_width(&f);
            for (alias, rebuilt) in aliases {
                let name = if let Some(w) = width {
                    format!("{alias}-{w}")
                } else {
                    f.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                };
                let entry = by_name
                    .entry(language.clone())
                    .or_default()
                    .entry(name.to_lowercase())
                    .or_default();
                entry.push(CaptureEntry {
                    folders: names.folders(ctx, &f),
                    file: f.clone(),
                    ext_rank: capture_extension_rank(&f),
                    rebuilt,
                });
                if width.is_none() {
                    break;
                }
            }
        }
        Captures {
            by_name,
            names: names.clone(),
        }
    }

    /// The board's own capture: its folders fit this board, and no other board of that name as well or better. Of several,
    /// the best fit, then the shortest way; between two equals nobody guesses, and the tile says it is not rendered yet.
    fn of(&self, ctx: &BuildCache, board: &Path, w: u32) -> Option<&Path> {
        let base = board.file_name()?.to_string_lossy().to_lowercase();
        let stem = norm_stem(board);
        let entries = self.names.boards.get(&stem);
        let own = entries.and_then(|entries| entries.iter().find(|entry| entry.1 == board));
        let fallback = if own.is_none() {
            let at = self.names.folders(ctx, board);
            let language = self.names.language(ctx, board);
            let logical = logical_key(ctx, &self.names.dir, board, &self.names.locales);
            let logical_stem = logical
                .rsplit('/')
                .next()
                .unwrap_or(&logical)
                .to_lowercase();
            Some((at, language, logical_stem))
        } else {
            None
        };
        let (at, language, logical_stem) = if let Some(own) = own {
            (&own.0, &own.3, &own.4)
        } else {
            let fallback = fallback.as_ref()?;
            (&fallback.0, &fallback.1, &fallback.2)
        };
        let logical_entries = self
            .names
            .logical_boards
            .get(&(language.clone(), logical_stem.clone()));
        let rivals: Vec<_> = logical_entries
            .into_iter()
            .flatten()
            .filter(|entry| entry.0 != *at && entry.2 == w)
            .collect();
        let mut spellings = vec![base, stem, logical_stem.clone()];
        spellings.dedup();
        let candidates = spellings
            .iter()
            .enumerate()
            .flat_map(|(spelling, name)| {
                let named = self
                    .by_name
                    .get(language)
                    .and_then(|by_name| by_name.get(&format!("{name}-{w}")));
                named.into_iter().flatten().map(move |c| (spelling, c))
            })
            .filter_map(|(spelling, entry)| {
                let fit = Names::fit(at, &entry.folders)?;
                let own_rank = (capture_name_rank(&entry.file, board), Reverse(fit.clone()));
                let theirs = rivals
                    .iter()
                    .filter_map(|board| {
                        Names::fit(&board.0, &entry.folders)
                            .map(|fit| (capture_name_rank(&entry.file, &board.1), Reverse(fit)))
                    })
                    .min();
                (theirs.as_ref().is_none_or(|theirs| own_rank.lt(theirs))).then_some((
                    (
                        usize::from(entry.rebuilt),
                        spelling,
                        Reverse(fit),
                        entry.folders.len(),
                        entry.ext_rank,
                    ),
                    entry,
                ))
            });
        let mut best_by_file: HashMap<&PathBuf, (CaptureRankKey, &CaptureEntry)> = HashMap::new();
        for (key, entry) in candidates {
            best_by_file
                .entry(&entry.file)
                .and_modify(|best| {
                    if key < best.0 {
                        *best = (key.clone(), entry);
                    }
                })
                .or_insert((key, entry));
        }
        let mut found: Vec<_> = best_by_file
            .into_values()
            .map(|(key, entry)| (key, &entry.folders, &entry.file))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(b.2)));
        let best = found.first()?;
        let tied: Vec<_> = found.iter().take_while(|x| x.0 == best.0).collect();
        if tied.iter().any(|x| x.1 != best.1) {
            None
        } else {
            Some(best.2.as_path())
        }
    }
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

fn epoch_ms_text(ms: u128) -> String {
    let secs = (ms / 1000).min(i64::MAX as u128) as i64;
    let days = secs.div_euclid(86_400);
    let day_secs = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        day_secs / 3_600,
        (day_secs / 60) % 60,
        day_secs % 60
    )
}

fn older_than_board_mark(age: CaptureAge) -> String {
    let title = format!(
        "Board files: {} · capture: {}",
        epoch_ms_text(age.board_ms),
        epoch_ms_text(age.capture_ms)
    );
    format!(
        " <span class=\"old\" title=\"{}\">Older than its board</span>",
        e(title)
    )
}

fn render_for(
    ctx: &BuildCache,
    file: &Path,
    w: u32,
    renders: &Captures,
    dir: &Path,
) -> (PathBuf, String, bool) {
    if let Some(hit) = renders.of(ctx, file, w) {
        return (hit.to_path_buf(), String::new(), false);
    }
    let mut rel = ctx.rel(dir, file).replace('\\', "/");
    for ext in [".html", ".htm"] {
        if rel.to_lowercase().ends_with(ext) {
            rel.truncate(rel.len() - ext.len());
        }
    }
    rel = rel.replace("../", "_up/");
    (
        book_dir(dir).join("shots").join(format!("{rel}-{w}.jpg")),
        format!("shots/{rel}-{w}.jpg"),
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn frame_fig(
    ctx: &BuildCache,
    file: &Path,
    title: &str,
    w: u32,
    h: u32,
    renders: &Captures,
    dir: &Path,
    out: &Path,
    locale: &str,
    kinds: &[&str],
    key: &str,
    label: Option<&str>,
    caption: Option<&str>,
    overlay: Option<&Path>,
) -> String {
    let phone_target = phone_board_file(ctx, dir, file);
    let rw = if phone_target { 390 } else { w };
    let rh = if phone_target { 844 } else { h };
    let (rf, generated_rel, generated) = render_for(ctx, file, rw, renders, dir);
    let src = if generated {
        url(&generated_rel)
    } else {
        ctx.rel_media(out, &rf)
    };
    let phone = w < 500;
    let cls = if phone { "b" } else { "wb" };
    let name = e(title);
    let over = overlay
        .map(|ov| {
            let r = e(ctx.rel_media(out, ov));
            format!("<a class=\"cap\" href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"Now\" onerror=\"this.parentNode.remove()\"></a>")
        })
        .unwrap_or_default();
    let img_cls = if !phone && phone_target {
        " class=\"ph\""
    } else {
        ""
    };
    let cap = if let Some(label) = label {
        format!(
            "<b>{}</b>{}",
            e(label),
            caption.map(|c| format!("<br>{}", e(c))).unwrap_or_default()
        )
    } else {
        caption.map(e).unwrap_or_else(|| name.clone())
    };
    let older = if overlay.is_none() {
        let grace_ms = if generated { 0 } else { BOARD_CAPTURE_GRACE_MS };
        ctx.capture_age(file, &rf, grace_ms).map(|age| {
            ctx.note_stale_mark(&rf);
            older_than_board_mark(age)
        })
    } else {
        None
    }
    .unwrap_or_default();
    let inner = format!(
        "<div class=\"tn\"><span class=\"nc\" aria-hidden=\"true\">{name}<br>not rendered yet: appbook thumbs</span><img src=\"{}\" width=\"{rw}\" height=\"{rh}\" loading=\"lazy\" alt=\"{name}\"{img_cls} onerror=\"this.remove()\"><a href=\"{}\" target=\"_blank\" aria-label=\"Open {name}\"></a>{over}</div><figcaption>{cap}{older}</figcaption>",
        e(src),
        e(ctx.rel_media(out, file))
    );
    fig(
        cls,
        locale,
        kinds.first().copied().unwrap_or("board"),
        kinds,
        key,
        inner,
    )
}

#[allow(clippy::too_many_arguments)]
fn shot_fig(
    ctx: &BuildCache,
    out: &Path,
    file: &Path,
    locale: Option<&str>,
    kind: &str,
    kinds: Option<&[&str]>,
    key: &str,
    wide: bool,
    caption: Option<&str>,
    cls: Option<&str>,
) -> String {
    let r = e(ctx.rel_media(out, file));
    let class = cls
        .map(str::to_string)
        .unwrap_or_else(|| format!("s {}", if wide { "w" } else { "n" }));
    let cap = caption.unwrap_or_else(|| file.file_name().and_then(|x| x.to_str()).unwrap_or(""));
    let inner = format!("<div class=\"sh\"><a href=\"{r}\" target=\"_blank\"><img src=\"{r}\" loading=\"lazy\" alt=\"{}\"></a></div>{}", e(cap), caption.map(|c| format!("<figcaption>{}</figcaption>", e(c))).unwrap_or_default());
    fig(
        &class,
        locale.unwrap_or("*"),
        kind,
        kinds.unwrap_or(&[kind]),
        key,
        inner,
    )
}

#[derive(Clone)]
struct CaptureIdx {
    f: PathBuf,
    name: String,
    stem: String,
    loc: Option<String>,
    prefixes: Vec<(String, String)>,
}

struct CaptureProbe {
    probe: PathBuf,
    name: String,
}

fn capture_probe_detail(
    file: &Path,
    spellings: &[(String, String)],
    legacy_prefix: impl Fn(&str, &str) -> bool,
) -> CaptureProbe {
    let stripped = strip_width(file);
    let language_stem = stripped
        .strip_suffix(".html")
        .or_else(|| stripped.strip_suffix(".htm"))
        .unwrap_or(&stripped);
    let probe_with_stem = |stem: &str| {
        let mut probe = file.to_path_buf();
        let ext = file
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| format!(".{x}"))
            .unwrap_or_default();
        probe.set_file_name(format!("{stem}{ext}"));
        probe
    };
    if let Some((_, suffix_len)) = locale_suffix_in_stem(language_stem, spellings) {
        let mut name = stripped.clone();
        if language_stem == stripped.as_str() {
            name.truncate(name.len().saturating_sub(suffix_len));
        }
        let probe = if language_stem == stripped.as_str() {
            file.to_path_buf()
        } else {
            probe_with_stem(language_stem)
        };
        return CaptureProbe { probe, name };
    }
    let normalized = language_stem.replace('_', "-");
    let prefixed: Vec<_> = spellings
        .iter()
        .filter_map(|(raw, locale)| {
            let prefix = format!("{raw}-");
            normalized.starts_with(&prefix).then(|| {
                let rest = language_stem[prefix.len()..].to_string();
                (raw.clone(), locale.clone(), rest)
            })
        })
        .collect();
    if let Some((raw, _, rest)) = prefixed
        .iter()
        .find(|(_, _, rest)| legacy_prefix(&stripped, rest))
    {
        CaptureProbe {
            probe: probe_with_stem(&format!("{rest}-{raw}")),
            name: rest.clone(),
        }
    } else {
        CaptureProbe {
            probe: file.to_path_buf(),
            name: stripped,
        }
    }
}

/// `shots:` only: a board capture's exact board name wins; the legacy prefix reads as a locale
/// only when it leaves the name of a real board and does not take one itself.
fn capture_probe_for_boards(file: &Path, names: &Names) -> (PathBuf, String) {
    let found = capture_probe_for_boards_detail(file, names);
    (found.probe, found.name)
}

fn capture_probe_for_boards_detail(file: &Path, names: &Names) -> CaptureProbe {
    capture_probe_detail(file, &names.spellings, |full, rest| {
        !names.board_names.contains(full) && names.board_rest_names.contains(rest)
    })
}

fn capture_index(
    ctx: &BuildCache,
    dir: &Path,
    files: &[PathBuf],
    locales: &[String],
    names: &Names,
) -> Vec<CaptureIdx> {
    files
        .iter()
        .map(|f| {
            let name = strip_width(f);
            let language_stem = name
                .strip_suffix(".html")
                .or_else(|| name.strip_suffix(".htm"))
                .unwrap_or(&name);
            let mut stem = name.clone();
            let suffix_locale = locale_suffix_in_stem(language_stem, &names.spellings).map(
                |(locale, suffix_len)| {
                    let end = language_stem.len();
                    stem.replace_range(end - suffix_len..end, "");
                    locale
                },
            );
            let loc = suffix_locale.or_else(|| path_language(ctx, dir, f, locales).locale);
            let normalized = language_stem.replace('_', "-");
            let prefixes = if names.board_names.contains(&name) {
                Vec::new()
            } else {
                names
                    .spellings
                    .iter()
                    .filter_map(|(raw, locale)| {
                        let prefix = format!("{raw}-");
                        normalized.starts_with(&prefix).then(|| {
                            let rest = language_stem[prefix.len()..].to_string();
                            (locale.clone(), rest)
                        })
                    })
                    .collect()
            };
            CaptureIdx {
                f: f.clone(),
                name,
                stem,
                loc,
                prefixes,
            }
        })
        .collect()
}

#[derive(PartialEq)]
struct BoardCaptureKey {
    stem: String,
    stripped: String,
    file_name: String,
    spellings: Rc<LocaleSpellings>,
}

fn board_capture_key(
    ctx: &BuildCache,
    dir: &Path,
    board: &Path,
    locales: &[String],
) -> BoardCaptureKey {
    let key = logical_key(ctx, dir, board, locales).to_lowercase();
    BoardCaptureKey {
        stem: key.rsplit('/').next().unwrap_or(&key).to_string(),
        stripped: strip_width(board),
        file_name: board
            .file_name()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_lowercase(),
        spellings: ctx.locale_spellings(locales),
    }
}

fn ends_with_hyphen_part(value: &str, suffix: &str) -> bool {
    !suffix.is_empty()
        && value.len() > suffix.len()
        && value.ends_with(suffix)
        && value.as_bytes()[value.len() - suffix.len() - 1] == b'-'
}

/// Whether a leading locale spelling is a language is decided for one capture and one board:
/// exact names first, then exact logical names, board tails, and loose capture tails. A prefix
/// only lends its language to the line it matches; a file named exactly like a board has no prefixes.
fn capture_match(x: &CaptureIdx, board: &BoardCaptureKey) -> Option<((u8, u8), Option<String>)> {
    if x.name.is_empty() {
        return None;
    }
    if x.name == board.stripped || x.name == board.file_name {
        return Some(((0, 0), x.loc.clone()));
    }
    if x.stem == board.stem {
        return Some(((1, 0), x.loc.clone()));
    }
    if let Some((locale, _)) = x
        .prefixes
        .iter()
        .find(|(_, rest)| !rest.is_empty() && rest == &board.stem)
    {
        return Some(((1, 1), Some(locale.clone())));
    }
    if ends_with_hyphen_part(&board.stem, &x.name) {
        return Some(((2, 0), x.loc.clone()));
    }
    if x.stem != x.name && ends_with_hyphen_part(&board.stem, &x.stem) {
        return Some(((2, 0), x.loc.clone()));
    }
    if let Some((locale, _)) = x
        .prefixes
        .iter()
        .find(|(_, rest)| ends_with_hyphen_part(&board.stem, rest))
    {
        return Some(((2, 1), Some(locale.clone())));
    }
    let loose = |name: &str| {
        if !ends_with_hyphen_part(name, &board.stem) {
            return None;
        }
        let beginning = norm_locale(&name[..name.len() - board.stem.len() - 1]);
        let beginning = beginning.split('-').next().unwrap_or_default();
        if let Some((_, locale)) = board
            .spellings
            .iter()
            .find(|(spelling, _)| spelling.as_str() == beginning)
        {
            return Some(((3, 0), x.loc.clone().or_else(|| Some(locale.clone()))));
        }
        Some(((4, 0), x.loc.clone()))
    };
    if let Some(found) =
        loose(&x.stem).or_else(|| (x.stem != x.name).then(|| loose(&x.name)).flatten())
    {
        return Some(found);
    }
    None
}

fn named_file_fits(
    x: &CaptureIdx,
    target_key: &BoardCaptureKey,
    target_locale: &str,
    dflt: &str,
) -> bool {
    if let Some(locale) = &x.loc {
        return locale == target_locale;
    }
    if let Some((rank, language)) = capture_match(x, target_key) {
        if rank == (1, 1) {
            return language.as_deref() == Some(target_locale);
        }
    }
    target_locale == dflt || x.prefixes.iter().any(|(locale, _)| locale == target_locale)
}

struct CaptureMatch {
    rank: (u8, u8),
    language: Option<String>,
    capture: CaptureIdx,
}

fn capture_matches(idx: &[CaptureIdx], board: &BoardCaptureKey) -> Vec<CaptureMatch> {
    let mut out: Vec<_> = idx
        .iter()
        .filter_map(|x| {
            capture_match(x, board).map(|(rank, language)| CaptureMatch {
                rank,
                language,
                capture: x.clone(),
            })
        })
        .collect();
    out.sort_by_key(|x| x.rank);
    out
}

fn cached_capture_matches(
    cache: &mut Vec<(BoardCaptureKey, Rc<Vec<CaptureMatch>>)>,
    idx: &[CaptureIdx],
    board: BoardCaptureKey,
) -> Rc<Vec<CaptureMatch>> {
    if let Some((_, matches)) = cache.iter().find(|(key, _)| key == &board) {
        return matches.clone();
    }
    let matches = Rc::new(capture_matches(idx, &board));
    cache.push((board, matches.clone()));
    matches
}

const REFERENCE_CAPTURE_KINDS: [&str; 4] = ["landing", "store", "onboarding", "product"];

fn capture_folder(caps: Option<&Mapping>, key: &str) -> Option<String> {
    let mut folder = None;
    if let Some(caps) = caps {
        for (k, v) in caps {
            if value_string(k).trim().eq_ignore_ascii_case(key) && v.is_string() {
                folder = Some(value_string(v));
            }
        }
    }
    folder
}

fn beside_index(ctx: &BuildCache, s: &Spec, dir: &Path) -> BesideMap {
    let reference_on = part_obj(s, "reference").is_some();
    let mut out = BesideMap::new();
    let norm = |x: &str| {
        HTML_EXT_RE
            .replace(&x.replace('\\', "/"), "")
            .to_lowercase()
    };
    for c in get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
    {
        let name = opt_string(prop(Some(&c), "name")).unwrap_or_default();
        let caps = obj(prop(Some(&c), "captures"));
        let has_beside = caps.is_some_and(|caps| {
            caps.iter()
                .any(|(k, _)| value_string(k).trim().eq_ignore_ascii_case("beside"))
        });
        if !has_beside {
            continue;
        }
        let roots: Vec<String> = REFERENCE_CAPTURE_KINDS
            .iter()
            .filter_map(|kind| capture_folder(caps, kind))
            .collect();
        let root_rels: Vec<String> = if reference_on {
            roots
                .iter()
                .map(|root| ctx.rel(dir, &dir.join(root)))
                .collect()
        } else {
            Vec::new()
        };
        let mut reference_files: Option<HashSet<String>> = None;
        let Some(caps) = caps else {
            continue;
        };
        for (k, raw) in caps {
            if !value_string(k).trim().eq_ignore_ascii_case("beside") {
                continue;
            }
            let Some(pairs) = raw.as_mapping() else {
                continue;
            };
            for (board, input) in pairs {
                let files = ctx.scan_files(dir, Some(input), true);
                if files.is_empty() {
                    continue;
                }
                let key = norm(&value_string(board));
                let at = out.entry(key).or_default();
                for file in files {
                    let rel = ctx.rel(dir, &file);
                    let under_reference = root_rels.iter().any(|root| {
                        root.is_empty()
                            || rel
                                .strip_prefix(root)
                                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    });
                    let reference = reference_on && under_reference && {
                        let reference_files = reference_files.get_or_insert_with(|| {
                            let mut files = HashSet::new();
                            for folder in &roots {
                                for file in ctx.tree(&dir.join(folder), true).iter() {
                                    files.insert(ctx.rel(dir, file));
                                }
                            }
                            files
                        });
                        reference_files.contains(&rel)
                    };
                    at.push(BesideHit {
                        file,
                        competitor: name.clone(),
                        reference,
                    });
                }
            }
        }
    }
    out
}

fn beside_for(idx: &BesideMap, key: &str) -> Vec<BesideHit> {
    let clean = key.replace('\\', "/").to_lowercase();
    let base = clean.rsplit('/').next().unwrap_or(&clean).to_string();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for k in [clean, base] {
        if let Some(xs) = idx.get(&k) {
            for x in xs {
                if seen.insert(x.file.clone()) {
                    out.push(x.clone());
                }
            }
        }
    }
    out
}

fn beside_caption(hit: &BesideHit) -> String {
    format!(
        "{} · {}",
        hit.competitor,
        titleize(hit.file.file_stem().and_then(|x| x.to_str()).unwrap_or(""))
    )
}

fn screen_variant_group(key: &str) -> String {
    match key.rsplit_once('/') {
        Some((folder, name)) => format!("{folder}/{}", SIZE_SUFFIX_RE.replace(name, "")),
        None => SIZE_SUFFIX_RE.replace(key, "").to_string(),
    }
}

fn nav_for(prefix: &str, sections: &[String]) -> String {
    if sections.is_empty() {
        return String::new();
    }
    format!(
        "<div class=\"nav\">{}</div>",
        sections
            .iter()
            .map(|x| format!("<a href=\"#{prefix}-{}\">{}</a>", file_slug(x), e(x)))
            .join("")
    )
}

#[derive(Clone)]
struct StepPack {
    index: usize,
    title: Option<String>,
    note: Option<String>,
    files: Vec<PathBuf>,
    key: String,
}

#[derive(Clone)]
struct RowBoard {
    file: PathBuf,
    locale: String,
}

#[derive(Clone)]
struct RowPack {
    title: String,
    note: Option<String>,
    boards: Vec<RowBoard>,
}

struct SectionPack {
    sc: Mapping,
    rows: BTreeMap<String, RowPack>,
    steps: Vec<StepPack>,
    renders: Rc<Captures>,
    now: Rc<Vec<CaptureIdx>>,
}

fn section_boards(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    book: &Mapping,
    names: &Rc<Names>,
    shared_renders: Option<&Rc<Captures>>,
) -> Vec<SectionPack> {
    let locales = string_list(get(s, "market.locales"));
    let dflt = first_locale(s);
    let app = opt_string(get(s, "app.name")).unwrap_or_default();
    let superseded: HashSet<String> = listify(book.get(yaml_key("superseded")))
        .into_iter()
        .map(|x| x.to_lowercase())
        .collect();
    let mut default_renders: Option<Rc<Captures>> = shared_renders.cloned();
    let mut default_now: Option<Rc<Vec<CaptureIdx>>> = None;
    let mut out = Vec::new();
    for scv in book
        .get(yaml_key("sections"))
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
    {
        let Some(sc) = scv.as_mapping().cloned() else {
            continue;
        };
        let section_name =
            opt_string(sc.get(yaml_key("section"))).unwrap_or_else(|| "Section".into());
        let mut flow_files = HashSet::new();
        for fl in book
            .get(yaml_key("flows"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
        {
            let flsec = opt_string(prop(Some(&fl), "section"));
            if flsec.is_none() || flsec.as_deref() == Some(section_name.as_str()) {
                for x in listify(prop(Some(&fl), "boards")) {
                    flow_files.insert(dir.join(x));
                }
            }
        }
        let mut steps = Vec::new();
        for (index, st) in sc
            .get(yaml_key("steps"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let files = ctx
                .scan_files(dir, step_boards(&st), false)
                .into_iter()
                .filter(|f| html_file(f))
                .collect::<Vec<_>>();
            let key = files
                .first()
                .map(|f| logical_key(ctx, dir, f, &locales))
                .unwrap_or_default();
            let say = |field| opt_string(st.is_mapping().then(|| prop(Some(&st), field)).flatten());
            steps.push(StepPack {
                index,
                title: say("title"),
                note: say("note"),
                files,
                key,
            });
        }
        let mut files = ctx.scan_files(dir, sc.get(yaml_key("boards")), false);
        for st in &steps {
            files.extend(st.files.clone());
        }
        files.sort();
        files.dedup();
        let mut rows = BTreeMap::<String, RowPack>::new();
        for f in files
            .into_iter()
            .filter(|f| html_file(f) && !flow_files.contains(f))
        {
            let key = logical_key(ctx, dir, &f, &locales);
            let base = key.rsplit('/').next().unwrap_or(&key).to_lowercase();
            if superseded.contains(&base) || superseded.contains(&key.to_lowercase()) {
                continue;
            }
            let loc = path_locale(ctx, dir, &f, &locales).unwrap_or_else(|| dflt.clone());
            let title = titleize(key.rsplit('/').next().unwrap_or(&key));
            rows.entry(key.clone())
                .or_insert_with(|| RowPack {
                    title,
                    note: None,
                    boards: vec![],
                })
                .boards
                .push(RowBoard {
                    file: f,
                    locale: loc,
                });
        }
        // a title that several rows share names none of them: the file name does
        let mut used = HashMap::<String, usize>::new();
        let said: Vec<_> = rows
            .values()
            .map(|row| {
                let own = row.boards.iter().find(|b| b.locale == dflt);
                let says = own
                    .or(row.boards.first())
                    .map(|b| ctx.board_says(&b.file, &app))
                    .unwrap_or_default();
                if let Some(t) = &says.0 {
                    *used.entry(t.to_lowercase()).or_default() += 1;
                }
                says
            })
            .collect();
        for (row, (title, note)) in rows.values_mut().zip(said) {
            row.note = note;
            if let Some(t) = title.filter(|t| used[&t.to_lowercase()] == 1) {
                row.title = t;
            }
        }
        let renders = if let Some(sc_shots) = sc.get(yaml_key("shots")) {
            Rc::new(Captures::new(
                ctx,
                ctx.scan_files(dir, Some(sc_shots), true),
                names,
            ))
        } else if !ctx.remember {
            Rc::new(Captures::new(
                ctx,
                ctx.scan_files(dir, book.get(yaml_key("shots")), true),
                names,
            ))
        } else {
            default_renders
                .get_or_insert_with(|| {
                    Rc::new(Captures::new(
                        ctx,
                        ctx.scan_files(dir, book.get(yaml_key("shots")), true),
                        names,
                    ))
                })
                .clone()
        };
        let now = if let Some(sc_now) = sc.get(yaml_key("now")) {
            let now_files = ctx.scan_files(dir, Some(sc_now), true);
            Rc::new(capture_index(ctx, dir, &now_files, &locales, names))
        } else if !ctx.remember {
            let now_files = ctx.scan_files(dir, book.get(yaml_key("now")), true);
            Rc::new(capture_index(ctx, dir, &now_files, &locales, names))
        } else {
            default_now
                .get_or_insert_with(|| {
                    let now_files = ctx.scan_files(dir, book.get(yaml_key("now")), true);
                    Rc::new(capture_index(ctx, dir, &now_files, &locales, names))
                })
                .clone()
        };
        out.push(SectionPack {
            sc,
            rows,
            steps,
            renders,
            now,
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_section_rows(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    sc: &Mapping,
    rows: &BTreeMap<String, RowPack>,
    steps: &[StepPack],
    renders: &Captures,
    now: &[CaptureIdx],
    beside: &BesideMap,
    prefix: &str,
    only_steps: bool,
    used_in: Option<&RefCell<UsedInMap>>,
) -> String {
    let reference_links = used_in.is_some();
    let dflt = first_locale(s);
    let locales = string_list(get(s, "market.locales"));
    let at: HashMap<String, &StepPack> = steps
        .iter()
        .filter(|st| !st.key.is_empty())
        .map(|st| (st.key.clone(), st))
        .collect();
    let mut entries: Vec<_> = rows
        .iter()
        .filter(|(key, _)| !only_steps || at.contains_key(*key))
        .collect();
    entries.sort_by(|(a, _), (b, _)| {
        let sa = at.get(*a).map(|x| x.index).unwrap_or(10_000);
        let sb = at.get(*b).map(|x| x.index).unwrap_or(10_000);
        sa.cmp(&sb).then_with(|| a.cmp(b))
    });
    let capture_language =
        |language: &Option<String>| language.clone().unwrap_or_else(|| dflt.clone());
    let mut match_cache = Vec::<(BoardCaptureKey, Rc<Vec<CaptureMatch>>)>::new();
    entries
        .into_iter()
        .map(|(key, row)| {
            let step = at.get(key);
            let row_title = step
                .map(|st| {
                    format!(
                        "{} · {}",
                        st.index + 1,
                        st.title.clone().unwrap_or_else(|| row.title.clone())
                    )
                })
                .unwrap_or_else(|| row.title.clone());
            let mut fs = String::new();
            let beside_hits = beside_for(beside, key);
            if let Some(used_in) = used_in {
                let group = screen_variant_group(key);
                for hit in beside_hits.iter().filter(|x| x.reference) {
                    let mut all_uses = used_in.borrow_mut();
                    let uses = all_uses.entry(ctx.rel(dir, &hit.file)).or_default();
                    if !uses
                        .iter()
                        .any(|(screen, _)| screen_variant_group(screen) == group)
                    {
                        uses.push((key.clone(), row_title.clone()));
                    }
                }
            }
            let mut sorted = row.boards.clone();
            sorted.sort_by(|a, b| a.locale.cmp(&b.locale));
            let mut matched = Vec::new();
            for b in &sorted {
                let board_key = board_capture_key(ctx, dir, &b.file, &locales);
                let matches = cached_capture_matches(&mut match_cache, now, board_key);
                matched.push((b, matches));
            }
            let caps = matched
                .first()
                .map(|(_, matches)| matches.as_slice())
                .unwrap_or(&[]);
            let capture_locale = |x: &CaptureMatch| capture_language(&x.language);
            let mut overlays = HashMap::<String, PathBuf>::new();
            for (b, matches) in &matched {
                let mut ranked: Vec<_> = matches
                    .iter()
                    .filter(|x| x.rank.0 < 3 && capture_locale(x) == b.locale)
                    .map(|x| (x.rank, &x.capture))
                    .collect();
                ranked.sort_by_key(|(rank, _)| *rank);
                if let Some((_, x)) = ranked.first() {
                    overlays.insert(b.locale.clone(), x.f.clone());
                }
            }
            let overlay_files: HashSet<PathBuf> = sorted
                .iter()
                .filter_map(|b| overlays.get(&b.locale).cloned())
                .collect();
            for (bi, b) in sorted.iter().enumerate() {
                let phone = opt_string(sc.get(yaml_key("size"))).unwrap_or_else(|| {
                    if prefix == "m" {
                        "phone".into()
                    } else {
                        "web".into()
                    }
                }) != "web";
                let (w, h) = if phone { PHONE_SIZE } else { WEB_SIZE };
                let over = overlays.get(&b.locale).cloned();
                let kinds: Vec<&str> = if over.is_some() {
                    vec!["live", "board"]
                } else {
                    vec!["board"]
                };
                let caption = if b.locale != dflt {
                    Some(format!(
                        "{} · {}",
                        titleize(key.rsplit('/').next().unwrap_or(key)),
                        locale_label(&b.locale, &locales)
                    ))
                } else {
                    None
                };
                fs.push_str(&frame_fig(
                    ctx,
                    &b.file,
                    &titleize(key.rsplit('/').next().unwrap_or(key)),
                    w,
                    h,
                    renders,
                    dir,
                    out,
                    &b.locale,
                    &kinds,
                    key,
                    None,
                    caption.as_deref(),
                    over.as_deref(),
                ));
                if bi == 0 {
                    for x in caps
                        .iter()
                        .filter(|x| !overlay_files.contains(&x.capture.f))
                    {
                        let loc = capture_locale(x);
                        fs.push_str(&shot_fig(
                            ctx,
                            out,
                            &x.capture.f,
                            Some(&loc),
                            "live",
                            None,
                            &format!("{key}#capture-{}", x.capture.f.display()),
                            false,
                            Some(&format!(
                                "{} · {}",
                                titleize(key.rsplit('/').next().unwrap_or(key)),
                                locale_label(&loc, &locales)
                            )),
                            None,
                        ));
                    }
                    for hit in &beside_hits {
                        fs.push_str(&shot_fig(
                            ctx,
                            out,
                            &hit.file,
                            None,
                            "ref",
                            None,
                            &format!("{key}#beside-{}", hit.file.display()),
                            false,
                            Some(&beside_caption(hit)),
                            None,
                        ));
                    }
                }
            }
            let note = step
                .and_then(|st| st.note.clone())
                .or_else(|| row.note.clone())
                .map(|n| format!("<p>{}</p>", e(n)))
                .unwrap_or_default();
            let informed = if reference_links {
                let mut seen = HashSet::new();
                let links = beside_hits
                    .iter()
                    .filter(|x| x.reference)
                    .filter_map(|hit| {
                        let target = format!(
                            "r-{}-{}",
                            file_slug(&hit.competitor),
                            ctx.rel(dir, &hit.file)
                        );
                        seen.insert(target.clone()).then(|| {
                            format!(
                                "<a href=\"#{}\">{}</a>",
                                e(encode_segment(&target)),
                                e(beside_caption(hit))
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                if links.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<p class=\"xref informed\">Informed by {}</p>",
                        links.join(", ")
                    )
                }
            } else {
                String::new()
            };
            format!(
                "<div class=\"row\"><h3>{}</h3>{note}{informed}<div class=\"fs\">{fs}</div></div>",
                e(row_title)
            )
        })
        .join("")
}

fn section_note(sc: &Mapping) -> String {
    opt_string(sc.get(yaml_key("note")))
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .map(|n| format!("<p class=\"note\">{}</p>", e(n)))
        .unwrap_or_default()
}

fn board_rows(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    book: &Mapping,
    prefix: &str,
    used_in: Option<&RefCell<UsedInMap>>,
) -> String {
    let names = ctx.names(s, dir);
    // gathered once: a flow shows many boards of one folder of captures
    let flow_captures = if book.contains_key(yaml_key("flows")) {
        Some(Rc::new(Captures::new(
            ctx,
            ctx.scan_files(dir, book.get(yaml_key("shots")), true),
            &names,
        )))
    } else {
        None
    };
    let dflt = first_locale(s);
    let locales = string_list(get(s, "market.locales"));
    let beside = ctx.beside(s, dir);
    let secs = section_boards(ctx, s, dir, book, &names, flow_captures.as_ref());
    let media = if prefix == "d" {
        desktop_images_with_ctx(ctx, s, dir, Some(out))
    } else {
        vec![]
    };
    let body = secs
        .iter()
        .map(|pack| {
            let section = opt_string(pack.sc.get(yaml_key("section"))).unwrap_or_else(|| "Section".into());
            let id = format!("{prefix}-{}", file_slug(&section));
            let rs = render_section_rows(ctx, s, dir, out, &pack.sc, &pack.rows, &pack.steps, &pack.renders, &pack.now, &beside, prefix, false, used_in);
            let mut images = String::new();
            for x in media.iter().filter(|x| x.section == section) {
                let stem = x.name.rsplit_once('.').map(|x| x.0).unwrap_or(&x.name);
                images.push_str(&format!(
                    "<div class=\"row\"><h3>{}</h3><div class=\"fs\">{}</div></div>",
                    e(titleize(stem)),
                    shot_fig(ctx, out, &x.file, None, "board", None, &format!("desktop-image-{}", x.file.display()), true, Some(&x.name), None)
                ));
            }
            let grid = if !rs.is_empty() || !images.is_empty() { format!("<div class=\"grp\">{rs}{images}</div>") } else { String::new() };
            let empty = if let Some(boards) = pack.sc.get(yaml_key("boards")) {
                let text = if boards.is_sequence() { listify(Some(boards)).join(", ") } else { value_string(boards) };
                format!("No board matches <code>{}</code>.", e(text))
            } else {
                "No boards yet: set <code>boards</code> for this section in appbook.yaml.".into()
            };
            let flow_list: Vec<Value> = book
                .get(yaml_key("flows"))
                .and_then(Value::as_sequence)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|fl| opt_string(prop(Some(fl), "section")).map(|x| x == section).unwrap_or(true))
                .collect();
            let mut headings = Vec::<String>::new();
            for fl in &flow_list {
                let h = opt_string(prop(Some(fl), "heading")).unwrap_or_default();
                if !headings.contains(&h) {
                    headings.push(h);
                }
            }
            let flow_html = headings
                .iter()
                .map(|heading| {
                    let rows_html = flow_list
                        .iter()
                        .filter(|fl| opt_string(prop(Some(fl), "heading")).unwrap_or_default() == *heading)
                        .map(|fl| {
                            let fs = listify(prop(Some(fl), "boards"))
                                .iter()
                                .map(|x| dir.join(x))
                                .filter(|f| f.exists())
                                .map(|f| {
                                    let is_phone = prefix == "m";
                                    let flow_locale = path_locale(ctx, dir, &f, &locales).unwrap_or_else(|| dflt.clone());
                                    let key = logical_key(ctx, dir, &f, &locales);
                                    frame_fig(ctx, &f, &titleize(f.file_stem().and_then(|x| x.to_str()).unwrap_or("")), if is_phone { 390 } else { 1280 }, if is_phone { 844 } else { 800 }, flow_captures.as_deref().unwrap(), dir, out, &flow_locale, &["board"], &key, None, None, None)
                                })
                                .join("<span class=\"arr\">→</span>");
                            format!(
                                "<div class=\"row prow flowrow\"><h3>{}</h3>{}<div class=\"fs\">{fs}</div></div>",
                                e(opt_string(prop(Some(fl), "title")).unwrap_or_default()),
                                opt_string(prop(Some(fl), "note")).map(|n| format!("<p>{}</p>", e(n))).unwrap_or_default()
                            )
                        })
                        .join("");
                    format!("{}<div class=\"grp flowgrp\">{rows_html}</div>", if heading.is_empty() { String::new() } else { format!("<h3 class=\"rs\">{}</h3>", e(heading)) })
                })
                .join("");
            let missing = format!(
                "<div class=\"row surfacemiss\" data-l=\"*\" data-k=\"board\" data-kinds=\"live board store ref\" data-key=\"missing-{id}\"><h3>No boards yet</h3><p>{empty}</p></div>"
            );
            let note = section_note(&pack.sc);
            format!("<h2 class=\"g\" id=\"{id}\">{}</h2>{note}{flow_html}{}", e(section), if !grid.is_empty() { grid } else if flow_html.is_empty() { missing } else { String::new() })
        })
        .join("");
    nav_for(
        prefix,
        &secs
            .iter()
            .map(|x| opt_string(x.sc.get(yaml_key("section"))).unwrap_or_default())
            .collect::<Vec<_>>(),
    ) + &body
}

#[derive(Clone, Debug)]
pub struct DesktopImage {
    pub section: String,
    pub file: PathBuf,
    pub name: String,
    pub remote: Option<String>,
}

fn desktop_images_with_ctx(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: Option<&Path>,
) -> Vec<DesktopImage> {
    let out = out.map(Path::to_path_buf).unwrap_or_else(|| book_dir(dir));
    let mut found = Vec::new();
    let mut remote_names = HashMap::<String, String>::new();
    if let Some(desktop) = part_obj(s, "desktop") {
        for sc in desktop
            .get(yaml_key("sections"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
        {
            let section =
                opt_string(prop(Some(&sc), "section")).unwrap_or_else(|| "Section".into());
            for raw in listify(prop(Some(&sc), "boards")) {
                if http_url(&raw) {
                    let Ok(u) = Url::parse(&raw) else { continue };
                    let extok = u
                        .path()
                        .rsplit('.')
                        .next()
                        .map(|x| {
                            matches!(x.to_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp")
                        })
                        .unwrap_or(false);
                    if !extok {
                        continue;
                    }
                    let base = u
                        .path_segments()
                        .and_then(|mut x| x.next_back())
                        .unwrap_or("image.jpg");
                    let decoded = urlencoding_decode(base).replace(['/', '\\'], "_");
                    let key = format!("{section}\0{decoded}");
                    remote_names.entry(key.clone()).or_insert(raw.clone());
                    let first = remote_names.get(&key).map(|x| x == &raw).unwrap_or(true);
                    let name = if first {
                        decoded.clone()
                    } else {
                        let hash = Sha256::digest(raw.as_bytes())
                            .iter()
                            .take(4)
                            .map(|b| format!("{b:02x}"))
                            .collect::<String>();
                        if let Some((stem, ext)) = decoded.rsplit_once('.') {
                            format!("{stem}-{hash}.{ext}")
                        } else {
                            format!("{decoded}-{hash}")
                        }
                    };
                    found.push(DesktopImage {
                        section: section.clone(),
                        remote: Some(raw),
                        file: out
                            .join("shots")
                            .join("desktop")
                            .join(if file_slug(&section).is_empty() {
                                "section".into()
                            } else {
                                file_slug(&section)
                            })
                            .join(&name),
                        name,
                    });
                } else {
                    for file in ctx
                        .scan_files(dir, Some(&Value::String(raw)), true)
                        .into_iter()
                        .filter(|f| {
                            f.extension()
                                .and_then(|x| x.to_str())
                                .map(|x| {
                                    matches!(
                                        x.to_ascii_lowercase().as_str(),
                                        "png" | "jpg" | "jpeg" | "webp"
                                    )
                                })
                                .unwrap_or(false)
                        })
                    {
                        let name = file
                            .file_name()
                            .and_then(|x| x.to_str())
                            .unwrap_or("image")
                            .to_string();
                        found.push(DesktopImage {
                            section: section.clone(),
                            name,
                            file,
                            remote: None,
                        });
                    }
                }
            }
        }
    }
    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|x| seen.insert(format!("{}\0{}", x.section, x.file.display())))
        .collect()
}

pub fn desktop_images(s: &Spec, dir: &Path, out: Option<&Path>) -> Vec<DesktopImage> {
    let ctx = BuildCache::new();
    desktop_images_with_ctx(&ctx, s, dir, out)
}

fn urlencoding_decode(x: &str) -> String {
    let mut out = Vec::new();
    let bytes = x.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&x[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn older_than_page_mark(age: CaptureAge) -> String {
    let title = format!(
        "Page files: {} · capture: {}",
        epoch_ms_text(age.board_ms),
        epoch_ms_text(age.capture_ms)
    );
    format!(
        " <span class=\"old\" title=\"{}\">Older than its page</span>",
        e(title)
    )
}

fn landing_site_rows(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    landing: &Mapping,
) -> String {
    let inventory = site_landing_inventory(landing, dir);
    ctx.note_site_problems(&inventory.problems);
    if inventory.pages.is_empty() {
        return String::new();
    }
    let Some(root) = inventory.root.as_ref() else {
        return String::new();
    };
    let locales = string_list(get(s, "market.locales"));
    let dflt = first_locale(s);
    let app = opt_string(get(s, "app.name")).unwrap_or_default();

    #[derive(Clone)]
    struct Variant {
        page: SitePage,
        file: PathBuf,
        locale: String,
    }
    #[derive(Default)]
    struct Row {
        title: String,
        note: Option<String>,
        variants: Vec<Variant>,
    }

    let mut rows = BTreeMap::<String, Row>::new();
    for page in inventory.pages {
        let file = root.join(&page.rel);
        let logical = logical_key(ctx, root, &file, &locales);
        let locale = path_locale(ctx, root, &file, &locales).unwrap_or_else(|| dflt.clone());
        rows.entry(format!("site/{logical}"))
            .or_default()
            .variants
            .push(Variant { page, file, locale });
    }

    let mut used = HashMap::<String, usize>::new();
    let said: Vec<_> = rows
        .values()
        .map(|row| {
            let own = row
                .variants
                .iter()
                .find(|x| x.locale == dflt)
                .or(row.variants.first());
            let says = own
                .map(|x| ctx.board_says(&x.file, &app))
                .unwrap_or_default();
            if let Some(t) = &says.0 {
                *used.entry(t.to_lowercase()).or_default() += 1;
            }
            (says, own.map(|x| x.page.rel.clone()).unwrap_or_default())
        })
        .collect();
    for (row, ((title, note), fallback)) in rows.values_mut().zip(said) {
        row.note = note;
        row.title = title
            .filter(|t| used[&t.to_lowercase()] == 1)
            .unwrap_or(fallback);
    }

    rows.iter()
        .map(|(logical, row)| {
            let fs = row
                .variants
                .iter()
                .flat_map(|x| {
                    [(390u32, 844u32), (1280u32, 800u32)]
                        .into_iter()
                        .map(|(w, _h)| {
                            let shot = site_shot_path(out, &x.page.rel, w);
                            let wide = w > 500;
                            let (bw, bh) = if wide { (448, 280) } else { (179, 388) };
                            let r = e(ctx.rel_media(out, &shot));
                            let capture_ms = ctx.file_mtime_ms(&shot);
                            let captured = capture_ms != 0
                                && fs::metadata(&shot).map(|m| m.len() > 0).unwrap_or(false);
                            let older = if captured
                                && capture_is_older(x.page.input_ms, capture_ms, 0)
                            {
                                ctx.note_stale_mark(&shot);
                                older_than_page_mark(CaptureAge {
                                    board_ms: x.page.input_ms,
                                    capture_ms,
                                })
                            } else {
                                String::new()
                            };
                            let open = if captured {
                                format!(" · <a href=\"{r}\" target=\"_blank\">open</a>")
                            } else {
                                String::new()
                            };
                            let name = e(&row.title);
                            let key = format!("{}#{}", logical, w);
                            let reason = if captured {
                                String::new()
                            } else {
                                read_capture_error(&shot)
                                    .unwrap_or_else(|| "not rendered yet: appbook thumbs".into())
                            };
                            fig(
                                "lv",
                                &x.locale,
                                "live",
                                &["live"],
                                &key,
                                format!("<div class=\"tn\" style=\"width:{bw}px;aspect-ratio:{bw}/{bh}\"><span class=\"nc\" aria-hidden=\"true\">{name}<br>{}</span><img src=\"{r}\" width=\"{w}\" loading=\"lazy\" alt=\"{name}\" onerror=\"this.remove()\"><a href=\"{r}\" target=\"_blank\" aria-label=\"Open {name}\"></a></div><figcaption>{w} px{open}{older}</figcaption>", e(&reason)),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .join("");
            let note = row
                .note
                .as_ref()
                .map(|n| format!("<p>{}</p>", e(n)))
                .unwrap_or_default();
            format!(
                "<div class=\"row prow\"><h3>{}</h3>{note}<div class=\"fs\">{fs}</div></div>",
                e(&row.title)
            )
        })
        .join("")
}

/// Width and height of a png, jpg, webp or ico from its header. Unreadable files and other formats give nothing.
fn raster_size(path: &Path) -> Option<(u32, u32)> {
    let mut bytes = vec![0u8; 65536];
    let read = std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut bytes))
        .ok()?;
    bytes.truncate(read);
    let ext = path.extension().and_then(|x| x.to_str())?.to_lowercase();
    match ext.as_str() {
        "png" => {
            if bytes.len() >= 24 && bytes[..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
                let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
                let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
                Some((w, h))
            } else {
                None
            }
        }
        "jpg" | "jpeg" => {
            let mut at = 2usize;
            while at + 9 < bytes.len() {
                if bytes[at] != 0xff {
                    at += 1;
                    continue;
                }
                let marker = bytes[at + 1];
                if (0xc0..=0xcf).contains(&marker)
                    && marker != 0xc4
                    && marker != 0xc8
                    && marker != 0xcc
                {
                    let h = u16::from_be_bytes(bytes[at + 5..at + 7].try_into().ok()?) as u32;
                    let w = u16::from_be_bytes(bytes[at + 7..at + 9].try_into().ok()?) as u32;
                    return Some((w, h));
                }
                if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                    at += 2;
                } else {
                    at += 2 + u16::from_be_bytes(bytes[at + 2..at + 4].try_into().ok()?) as usize;
                }
            }
            None
        }
        "webp" => {
            if bytes.len() < 30 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return None;
            }
            match &bytes[12..16] {
                b"VP8X" => {
                    let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
                    let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
                    Some((w, h))
                }
                b"VP8 " => {
                    let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3fff;
                    let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3fff;
                    Some((w, h))
                }
                b"VP8L" => {
                    let b0 = bytes[21] as u32;
                    let b1 = bytes[22] as u32;
                    let b2 = bytes[23] as u32;
                    let b3 = bytes[24] as u32;
                    let w = 1 + (b0 | ((b1 & 0x3f) << 8));
                    let h = 1 + (((b1 & 0xc0) >> 6) | (b2 << 2) | ((b3 & 0x0f) << 10));
                    Some((w, h))
                }
                _ => None,
            }
        }
        "ico" => {
            if bytes.len() < 6 {
                return None;
            }
            let count = u16::from_le_bytes(bytes[4..6].try_into().ok()?) as usize;
            let mut largest: Option<(u32, u32)> = None;
            for i in 0..count {
                let at = 6 + i * 16;
                if at + 2 > bytes.len() {
                    break;
                }
                let w = if bytes[at] == 0 {
                    256
                } else {
                    bytes[at] as u32
                };
                let h = if bytes[at + 1] == 0 {
                    256
                } else {
                    bytes[at + 1] as u32
                };
                if largest.is_none_or(|(lw, lh)| w * h > lw * lh) {
                    largest = Some((w, h));
                }
            }
            largest
        }
        _ => None,
    }
}

/// A sizes list from yaml, or the fallback when absent or empty. Entries that are no
/// whole number from 1 to 1024 are left out and named in the returned problem lines.
fn sizes_list(v: Option<&Value>, fallback: &[u32], field: &str) -> (Vec<u32>, Vec<String>) {
    let mut problems = Vec::new();
    let sizes = match v {
        Some(Value::Sequence(xs)) => {
            let mut sizes = Vec::new();
            for x in xs {
                match x.as_u64() {
                    Some(n) if (1..=1024).contains(&n) => sizes.push(n as u32),
                    _ => problems.push(format!(
                        "{field}: not a whole size from 1 to 1024: {}",
                        value_string(x)
                    )),
                }
            }
            sizes
        }
        Some(x) => {
            problems.push(format!("{field}: not a list of sizes: {}", value_string(x)));
            Vec::new()
        }
        None => Vec::new(),
    };
    let sizes = if sizes.is_empty() {
        fallback.to_vec()
    } else {
        sizes
    };
    (sizes, problems)
}

/// The Icons part: one row per file, the icon at each size on a light strip and a dark strip.
fn icons_part(ctx: &BuildCache, dir: &Path, out: &Path, icons: &Mapping) -> String {
    let (part_sizes, part_problems) = sizes_list(
        icons.get(yaml_key("sizes")),
        &[16, 24, 32, 60, 120],
        "parts.icons.sizes",
    );
    ctx.note_site_problems(&part_problems);
    let mut html = String::new();
    for line in &part_problems {
        html.push_str(&format!("<p class=\"note\">{}</p>", e(line)));
    }
    let sets = icons
        .get(yaml_key("sets"))
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    if sets.is_empty() {
        let line = "parts.icons.sets: no sets".to_string();
        ctx.note_site_problems(std::slice::from_ref(&line));
        html.push_str(&format!("<p class=\"note\">{}</p>", e(line)));
        return html;
    }
    struct Set {
        title: String,
        slug: String,
        note: Option<String>,
        sizes: Vec<u32>,
        problems: Vec<String>,
        files: Vec<PathBuf>,
    }
    let mut parsed = Vec::new();
    for (si, set) in sets.iter().enumerate() {
        let m = obj(Some(set));
        let title = m
            .and_then(|m| opt_string(m.get(yaml_key("title"))))
            .unwrap_or_else(|| format!("Set {}", si + 1));
        let mut problems = Vec::new();
        let entries: Vec<String> = match m.and_then(|m| m.get(yaml_key("files"))) {
            Some(Value::Sequence(xs)) => xs.iter().filter_map(|x| opt_string(Some(x))).collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        };
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in &entries {
            let matched: Vec<PathBuf> = ctx
                .scan_files(dir, Some(&Value::String(entry.clone())), true)
                .into_iter()
                .filter(|f| {
                    matches!(
                        f.extension()
                            .and_then(|x| x.to_str())
                            .map(|x| x.to_lowercase())
                            .as_deref(),
                        Some("svg" | "png" | "jpg" | "jpeg" | "webp" | "ico")
                    )
                })
                .collect();
            if matched.is_empty() {
                problems.push(format!("parts.icons.sets.files: no match: {entry}"));
            }
            for f in matched {
                if !files.contains(&f) {
                    files.push(f);
                }
            }
        }
        if entries.is_empty() {
            problems.push(format!("parts.icons.sets: no files in \"{title}\""));
        }
        let (sizes, size_problems) = sizes_list(
            m.and_then(|m| m.get(yaml_key("sizes"))),
            &part_sizes,
            "parts.icons.sets.sizes",
        );
        problems.extend(size_problems);
        ctx.note_site_problems(&problems);
        let mut slug = file_slug(&title);
        {
            let mut n = 2;
            while parsed.iter().any(|s: &Set| s.slug == slug) {
                slug = format!("{}-{n}", file_slug(&title));
                n += 1;
            }
        }
        parsed.push(Set {
            slug,
            title,
            note: m.and_then(|m| opt_string(m.get(yaml_key("note")))),
            sizes,
            problems,
            files,
        });
    }
    html.push_str(&format!(
        "<div class=\"nav\">{}</div>",
        parsed
            .iter()
            .map(|set| format!("<a href=\"#ic-{}\">{}</a>", e(&set.slug), e(&set.title)))
            .join("")
    ));
    for set in &parsed {
        html.push_str(&format!(
            "<h2 class=\"g\" id=\"ic-{}\">{}</h2>",
            e(&set.slug),
            e(&set.title)
        ));
        if let Some(note) = &set.note {
            html.push_str(&format!("<p class=\"note\">{}</p>", e(note)));
        }
        for line in &set.problems {
            html.push_str(&format!("<p class=\"note\">{}</p>", e(line)));
        }
        for f in &set.files {
            let name = f.file_name().and_then(|x| x.to_str()).unwrap_or("");
            let ext = f
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.to_lowercase())
                .unwrap_or_default();
            let pixels = if ext == "svg" {
                None
            } else {
                Some(raster_size(f))
            };
            let src = e(ctx.rel_media(out, f));
            let key = f
                .strip_prefix(dir)
                .unwrap_or(f)
                .to_string_lossy()
                .replace('\\', "/");
            let mut strips = String::new();
            for (cls, ground) in [("icg-l", "Light"), ("icg-d", "Dark")] {
                let mut cells = String::new();
                for size in &set.sizes {
                    let mark = match pixels {
                        Some(Some((w, h))) if w < *size && h < *size => {
                            format!(" · Smaller than {size} px")
                        }
                        _ => String::new(),
                    };
                    cells.push_str(&format!(
                        "<div class=\"iccell\"><img src=\"{src}\" alt=\"{}\" style=\"width:{size}px;height:{size}px\"><div class=\"iccap\">{size} px{mark}</div></div>",
                        e(name)
                    ));
                }
                strips.push_str(&format!(
                    "<div class=\"icstrip {cls}\"><div class=\"icsn\">{ground}</div><div class=\"icsr\">{cells}</div></div>"
                ));
            }
            html.push_str(&format!(
                "<div class=\"row icrow\" data-l=\"*\" data-k=\"icon\" data-kinds=\"live board store ref\" data-key=\"icon-{}-{}\"><h3>{}</h3>{strips}</div>",
                e(&set.slug),
                e(&key),
                e(name)
            ));
        }
    }
    html
}

/// WCAG 2 relative luminance of a hex colour.
fn hex_luminance(hex: &str) -> Option<f64> {
    let h = hex.trim().trim_start_matches('#');
    let h: String = if h.len() == 3 || h.len() == 4 {
        h.chars().flat_map(|c| [c, c]).collect()
    } else {
        h.to_string()
    };
    if h.len() != 6 && h.len() != 8 {
        return None;
    }
    let channel = |at: usize| -> Option<f64> {
        let v = u8::from_str_radix(h.get(at..at + 2)?, 16).ok()? as f64 / 255.0;
        Some(if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        })
    };
    Some(0.2126 * channel(0)? + 0.7152 * channel(2)? + 0.0722 * channel(4)?)
}

/// The WCAG 2 contrast ratio of two hex colours.
fn contrast_ratio(a: &str, b: &str) -> Option<f64> {
    let la = hex_luminance(a)?;
    let lb = hex_luminance(b)?;
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    Some((hi + 0.05) / (lo + 0.05))
}

/// The name split into words: at everything that is no letter or digit and at a
/// change from lower to upper case. A trailing number is part of no word.
fn name_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            cur.push(c);
            prev_lower = c.is_lowercase();
        } else {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// The name has the word `text` or `ink` (a trailing number is fine): "Text muted",
/// "ink-2", "textMuted" count; Pink, Link and Context do not.
fn is_text_or_ink(name: &str) -> bool {
    name_words(name).iter().any(|w| {
        let stem = w
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .to_lowercase();
        stem == "text" || stem == "ink"
    })
}

/// The hex digits carry an alpha channel (#RGBA or #RRGGBBAA).
fn hex_has_alpha(hex: &str) -> bool {
    let h = hex.trim().trim_start_matches('#');
    h.len() == 4 || h.len() == 8
}

/// One comma-separated font list as CSS: each name quoted, generic families bare.
fn is_generic_family(name: &str) -> bool {
    let l = name.to_lowercase();
    matches!(
        l.as_str(),
        "serif"
            | "sans-serif"
            | "monospace"
            | "system-ui"
            | "cursive"
            | "fantasy"
            | "math"
            | "emoji"
            | "fangsong"
    ) || l.starts_with("ui-")
}

/// The comma list as a css font-family value. Without a generic family at the end the
/// reader's browser would fall back to a serif, so `system-ui, sans-serif` closes it.
fn css_family_list(raw: &str) -> String {
    let parts: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(|f| {
            let clean: String = f
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-'))
                .collect::<String>()
                .trim()
                .to_string();
            if is_generic_family(&clean) || clean.is_empty() {
                clean
            } else {
                format!("'{clean}'")
            }
        })
        .collect();
    let generic = raw
        .split(',')
        .map(str::trim)
        .any(|f| is_generic_family(f.trim_matches(['\'', '"'])));
    let list = parts.join(", ");
    if !list.is_empty() && !generic {
        format!("{list}, system-ui, sans-serif")
    } else {
        list
    }
}

/// The first family of a list, when it is a concrete font the reader may not have.
fn first_named_family(raw: &str) -> Option<String> {
    let first = raw.split(',').next()?.trim().trim_matches(['\'', '"']);
    if first.is_empty() || is_generic_family(first) {
        None
    } else {
        Some(first.to_string())
    }
}

/// One part of a selector list: the root in its plain, dark or dark-media form, or not read.
#[derive(PartialEq, Clone, Copy, Debug)]
enum RootForm {
    Plain,
    Dark,
    DarkMedia,
    NotRoot,
}

fn root_form(part: &str) -> RootForm {
    let mut n = part.trim().to_lowercase().replace(['\'', '"'], "");
    for around in ['[', ']', '(', ')', '=', ':'] {
        n = n.replace(&format!(" {around}"), &around.to_string());
        n = n.replace(&format!("{around} "), &around.to_string());
    }
    if n.contains(char::is_whitespace) || n.contains('>') || n.contains('+') || n.contains('~') {
        return RootForm::NotRoot;
    }
    match n.as_str() {
        ":root" | "html" => RootForm::Plain,
        ".dark"
        | "[data-theme=dark]"
        | ":root.dark"
        | "html.dark"
        | ":root[data-theme=dark]"
        | "html[data-theme=dark]"
        | "[data-theme=dark]:root"
        | "[data-theme=dark]html" => RootForm::Dark,
        ":root:not([data-theme=light])"
        | "html:not([data-theme=light])"
        | ":root:not(.light)"
        | "html:not(.light)" => RootForm::DarkMedia,
        _ => RootForm::NotRoot,
    }
}

/// Which sides one rule is read for, decided by its selector and the blocks around it
/// alone: exactly one block that is no at-rule may enclose the declaration — the selector —
/// and the at-rules on the way are `@layer` or prefers-color-scheme media of one scheme;
/// anything else refuses the rule. A list with both roots gives the value to both sides.
fn rule_theme(chain: &[String]) -> (bool, bool) {
    let mut selector: Option<&str> = None;
    let mut non_at = 0usize;
    let mut media = 0i8; // 0 none, 1 light, 2 dark, -1 refused
    for block in chain {
        let t = block.trim();
        if !t.starts_with('@') {
            non_at += 1;
            selector = Some(t);
            continue;
        }
        let l = t.to_lowercase();
        if l.starts_with("@layer") {
            continue;
        }
        if let Some(cond) = l.strip_prefix("@media") {
            let flat: String = cond.chars().filter(|c| !c.is_whitespace()).collect();
            let this = if flat == "(prefers-color-scheme:dark)" {
                2
            } else if flat == "(prefers-color-scheme:light)" {
                1
            } else {
                return (false, false);
            };
            // light inside dark or dark inside light is a contradiction: not read;
            // the same query nested in itself only restates the same side
            if media != 0 && media != this {
                return (false, false);
            }
            media = this;
        } else {
            return (false, false);
        }
    }
    if non_at != 1 {
        return (false, false);
    }
    let Some(selector) = selector else {
        return (false, false);
    };
    let mut light = false;
    let mut dark = false;
    for part in selector.split(',') {
        match root_form(part) {
            RootForm::Plain => {
                if media == 2 {
                    dark = true;
                } else {
                    light = true;
                }
            }
            RootForm::Dark => dark = true,
            RootForm::DarkMedia => {
                if media == 2 {
                    dark = true;
                }
            }
            RootForm::NotRoot => {}
        }
    }
    (light, dark)
}

/// What one token file gives the Design system part.
struct TokenRead {
    light: Vec<(String, String)>,
    dark: Vec<(String, String)>,
    /// Tokens that are no hex on every side they are declared; they are not shown.
    skipped: usize,
    /// Hex custom properties in rules that were not read.
    unread_hex: usize,
    /// The file holds at least one rule read as dark.
    dark_rules: bool,
}

/// Custom properties of one CSS file, without a CSS library. Which rule counts for light,
/// dark or not at all is `rule_theme`'s decision alone. Comments and strings are stripped
/// first, so they cannot break the parse.
fn css_custom_properties(css: &str) -> TokenRead {
    let mut clean = String::with_capacity(css.len());
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'*') => {
                let mut prev = ' ';
                for x in chars.by_ref() {
                    if prev == '*' && x == '/' {
                        break;
                    }
                    prev = x;
                }
            }
            q @ ('\'' | '"') => {
                clean.push(q);
                let mut escaped = false;
                for x in chars.by_ref() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if x == '\\' {
                        escaped = true;
                        continue;
                    }
                    if x == q {
                        clean.push(q);
                        break;
                    }
                    clean.push(if matches!(x, '{' | '}' | ';' | ':') {
                        ' '
                    } else {
                        x
                    });
                }
            }
            _ => clean.push(c),
        }
    }
    struct Decl {
        chain: Vec<String>,
        name: String,
        value: String,
    }
    let mut decls: Vec<Decl> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut depth = String::new();
    for c in clean.chars() {
        match c {
            '{' => {
                stack.push(text.trim().to_string());
                text.clear();
                depth.push('{');
            }
            '}' => {
                for part in text.split(';') {
                    if let Some((n, v)) = part.split_once(':') {
                        let n = n.trim();
                        if n.starts_with("--") {
                            decls.push(Decl {
                                chain: stack.clone(),
                                name: n.trim_start_matches('-').to_string(),
                                value: v.trim().to_string(),
                            });
                        }
                    }
                }
                text.clear();
                stack.pop();
                depth.pop();
            }
            ';' if stack.is_empty() => text.clear(),
            ';' => {
                for part in text.split(';').collect::<Vec<_>>() {
                    if let Some((n, v)) = part.split_once(':') {
                        let n = n.trim();
                        if n.starts_with("--") {
                            decls.push(Decl {
                                chain: stack.clone(),
                                name: n.trim_start_matches('-').to_string(),
                                value: v.trim().to_string(),
                            });
                        }
                    }
                }
                text.clear();
            }
            _ => text.push(c),
        }
    }
    let _ = depth;
    let hex_only = |v: &str| -> bool {
        let v = v.trim();
        v.starts_with('#') && HEX_COLOR_RE.is_match(v)
    };
    let mut read = TokenRead {
        light: Vec::new(),
        dark: Vec::new(),
        skipped: 0,
        unread_hex: 0,
        dark_rules: false,
    };
    let push = |list: &mut Vec<(String, String)>, name: &str, value: &str| {
        if let Some(x) = list.iter_mut().find(|(n, _)| n == name) {
            x.1 = value.to_string();
        } else {
            list.push((name.to_string(), value.to_string()));
        }
    };
    // the last declaration per token and side wins, hex or not
    for d in &decls {
        let (light, dark) = rule_theme(&d.chain);
        if dark {
            read.dark_rules = true;
        }
        if !light && !dark {
            if hex_only(&d.value) {
                read.unread_hex += 1;
            }
            continue;
        }
        if light {
            push(&mut read.light, &d.name, &d.value);
        }
        if dark {
            push(&mut read.dark, &d.name, &d.value);
        }
    }
    // a token that is no hex on every side it is declared is not shown and is counted
    let mut names: Vec<String> = read.light.iter().map(|(n, _)| n.clone()).collect();
    for (n, _) in &read.dark {
        if !names.contains(n) {
            names.push(n.clone());
        }
    }
    for name in names {
        let hexed = read
            .light
            .iter()
            .chain(read.dark.iter())
            .any(|(n, v)| *n == name && hex_only(v));
        if !hexed {
            read.skipped += 1;
            read.light.retain(|(n, _)| *n != name);
            read.dark.retain(|(n, _)| *n != name);
        }
    }
    read
}

/// The Design system part: colours as a swatch table, type styles in their own shape.
/// With `system: {}` the answers of `direction.colours` and `direction.type` show, unnamed.
fn system_part(ctx: &BuildCache, s: &Spec, dir: &Path, system: &Mapping) -> String {
    let attrs = "data-l=\"*\" data-k=\"system\" data-kinds=\"live board store ref\"";
    let mut html = String::new();
    let mut problems: Vec<String> = Vec::new();
    /// What one side of one colour really is; cell, ratio and background all read this.
    #[derive(Clone, Debug, PartialEq)]
    enum SideVal {
        /// A hex colour: swatch, value, ratio possible.
        Hex(String),
        /// Declared, but no hex (`var(--x)`, `rgb(…)`): text only, no swatch, no ratio.
        Text(String),
        /// The dark side when nothing declares it but the light value carries over.
        Same,
        /// The dark side of a token when no dark rule was read in the file.
        Unknown,
        /// The light side of a dark-only token.
        NotSet,
    }
    let side_of = |v: &str| {
        let v = v.trim();
        if v.starts_with('#') && HEX_COLOR_RE.is_match(v) {
            SideVal::Hex(v.to_string())
        } else {
            SideVal::Text(v.to_string())
        }
    };
    struct Colour {
        name: String,
        light_raw: Option<String>,
        dark_raw: Option<String>,
        note: Option<String>,
        /// The values come from the token file, so a missing dark side means what the file means.
        token_values: bool,
        light: SideVal,
        dark: SideVal,
    }
    let mut entries: Vec<Colour> = Vec::new();
    match system.get(yaml_key("colours")) {
        Some(Value::Sequence(xs)) => {
            for (ci, x) in xs.iter().enumerate() {
                match obj(Some(x)) {
                    Some(m) => {
                        let name = opt_string(m.get(yaml_key("name")))
                            .unwrap_or_else(|| format!("Colour {}", ci + 1));
                        entries.push(Colour {
                            name,
                            light_raw: opt_string(m.get(yaml_key("light"))),
                            dark_raw: opt_string(m.get(yaml_key("dark"))),
                            note: opt_string(m.get(yaml_key("note"))),
                            token_values: false,
                            light: SideVal::NotSet,
                            dark: SideVal::NotSet,
                        });
                    }
                    None => problems.push(format!(
                        "parts.system.colours: entry {} is no mapping",
                        ci + 1
                    )),
                }
            }
        }
        Some(x) if !x.is_null() => {
            problems.push("parts.system.colours: not a list".to_string());
        }
        _ => {}
    }
    let type_entries: Vec<&Mapping> = match system.get(yaml_key("type")) {
        Some(Value::Sequence(xs)) => {
            let mut out = Vec::new();
            for (ti, x) in xs.iter().enumerate() {
                match obj(Some(x)) {
                    Some(m) => out.push(m),
                    None => {
                        problems.push(format!("parts.system.type: entry {} is no mapping", ti + 1))
                    }
                }
            }
            out
        }
        Some(x) if !x.is_null() => {
            problems.push("parts.system.type: not a list".to_string());
            Vec::new()
        }
        _ => Vec::new(),
    };
    let direction_family = opt_string(get(s, "direction.type")).unwrap_or_default();
    let mut token_rows: Vec<Colour> = Vec::new();
    let mut tokens_dark_rules = false;
    if let Some(tokens) = opt_string(system.get(yaml_key("tokens"))) {
        match fs::read_to_string(dir.join(&tokens)) {
            Ok(css) => {
                let read = css_custom_properties(&css);
                tokens_dark_rules = read.dark_rules;
                if read.skipped > 0 {
                    problems.push(format!(
                        "parts.system.tokens: {} values skipped, no hex colour",
                        read.skipped
                    ));
                }
                if read.unread_hex > 0 {
                    problems.push(format!(
                        "parts.system.tokens: {} hex values in rules that are not read",
                        read.unread_hex
                    ));
                }
                // one token name per entry: the exact match first, else the first
                // without case; both sides come from that one token
                let mut names: Vec<String> = read.light.iter().map(|(n, _)| n.clone()).collect();
                for (n, _) in &read.dark {
                    if !names.contains(n) {
                        names.push(n.clone());
                    }
                }
                let one_token = |name: &str| -> Option<String> {
                    names
                        .iter()
                        .find(|n| **n == name)
                        .or_else(|| names.iter().find(|n| n.eq_ignore_ascii_case(name)))
                        .cloned()
                };
                let exact_in = |list: &[(String, String)], name: &str| -> Option<String> {
                    list.iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, v)| v.clone())
                };
                // entries without light take both sides of their one token, or are a problem
                for c in entries.iter_mut() {
                    if c.light_raw.is_none() {
                        if let Some(token) = one_token(&c.name) {
                            c.light_raw = exact_in(&read.light, &token);
                            if c.dark_raw.is_none() {
                                c.dark_raw = exact_in(&read.dark, &token);
                            }
                            c.token_values = true;
                        }
                    }
                }
                // only the one token an entry names is hidden, no other casing of it
                let mut claimed: Vec<String> = Vec::new();
                for c in entries.iter() {
                    if let Some(token) = one_token(&c.name) {
                        if !claimed.contains(&token) {
                            claimed.push(token);
                        }
                    }
                }
                for name in names {
                    if claimed.contains(&name) {
                        continue;
                    }
                    token_rows.push(Colour {
                        light_raw: read
                            .light
                            .iter()
                            .find(|(n, _)| *n == name)
                            .map(|(_, v)| v.clone()),
                        dark_raw: read
                            .dark
                            .iter()
                            .find(|(n, _)| *n == name)
                            .map(|(_, v)| v.clone()),
                        name,
                        note: None,
                        token_values: true,
                        light: SideVal::NotSet,
                        dark: SideVal::NotSet,
                    });
                }
            }
            Err(_) => problems.push(format!("parts.system.tokens: file not found: {tokens}")),
        }
    }
    // an entry is reported and dropped only when it has no light and took nothing
    // from a token; a dark-only inheritance keeps the row with a not-set light
    for c in entries.iter() {
        if c.light_raw.is_none() && !c.token_values {
            problems.push(format!("parts.system.colours: no light in \"{}\"", c.name));
        }
    }
    entries.retain(|c| c.light_raw.is_some() || c.token_values);
    // one state per colour and side, decided once; everything downstream reads it
    let finalize = |c: &mut Colour, dark_rules: bool| {
        c.light = match &c.light_raw {
            Some(v) => side_of(v),
            None => SideVal::NotSet,
        };
        c.dark = match (&c.dark_raw, c.token_values) {
            (Some(v), _) => side_of(v),
            (None, true) => {
                if dark_rules {
                    SideVal::Same
                } else {
                    SideVal::Unknown
                }
            }
            (None, false) => SideVal::Same,
        };
    };
    let mut colours: Vec<Colour> = entries.into_iter().chain(token_rows).collect();
    for c in colours.iter_mut() {
        finalize(c, tokens_dark_rules);
    }
    if colours.is_empty() {
        for x in string_list(get(s, "direction.colours")) {
            let mut c = Colour {
                name: String::new(),
                light_raw: Some(x),
                dark_raw: None,
                note: None,
                token_values: false,
                light: SideVal::NotSet,
                dark: SideVal::NotSet,
            };
            finalize(&mut c, tokens_dark_rules);
            colours.push(c);
        }
    }
    ctx.note_site_problems(&problems);
    for line in &problems {
        html.push_str(&format!("<p class=\"note\">{}</p>", e(line)));
    }
    let mut navs = Vec::new();
    if !colours.is_empty() {
        navs.push("<a href=\"#sy-colours\">Colours</a>".to_string());
    }
    if !type_entries.is_empty() || !direction_family.is_empty() {
        navs.push("<a href=\"#sy-type\">Type</a>".to_string());
    }
    if !navs.is_empty() {
        html.push_str(&format!("<div class=\"nav\">{}</div>", navs.join("")));
    }
    // the background is a colour like any other: its sides go through the same states
    let background = colours
        .iter()
        .find(|c| c.name == "background")
        .or_else(|| {
            colours
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case("background"))
        })
        .map(|c| (c.light.clone(), c.dark.clone()));
    let opaque = |v: &str| {
        v.trim().starts_with('#') && HEX_COLOR_RE.is_match(v.trim()) && !hex_has_alpha(v.trim())
    };
    // the hex one side resolves to, Same carrying the light value over; nothing else has one
    let side_hex = |side: &SideVal, light: &SideVal| -> Option<String> {
        match side {
            SideVal::Hex(v) if opaque(v) => Some(v.trim().to_string()),
            SideVal::Same => match light {
                SideVal::Hex(v) if opaque(v) => Some(v.trim().to_string()),
                _ => None,
            },
            _ => None,
        }
    };
    if !colours.is_empty() {
        html.push_str("<h2 class=\"g\" id=\"sy-colours\">Colours</h2>");
        if colours.iter().any(|c| c.dark == SideVal::Unknown) {
            html.push_str("<p class=\"note\">no dark rule was read in this file</p>");
        }
        html.push_str("<div class=\"sysgrid\">");
        let mut used_keys: Vec<String> = Vec::new();
        for (ci, c) in colours.iter().enumerate() {
            let base = if c.name.is_empty() {
                format!("system-colour-n{ci}")
            } else {
                format!("system-colour-{}", file_slug(&c.name))
            };
            let mut key = base.clone();
            let mut n = 2;
            while used_keys.contains(&key) {
                key = format!("{base}-{n}");
                n += 1;
            }
            used_keys.push(key.clone());
            // a ratio exists only when the colour and the background of that side both
            // resolve to an opaque hex
            let wants_contrast = is_text_or_ink(&c.name) && background.is_some();
            let ratio_html =
                |side: &SideVal, bg_side: Option<&SideVal>, bg_light: Option<&SideVal>| {
                    if !wants_contrast {
                        return String::new();
                    }
                    let value = side_hex(side, &c.light);
                    let bg = bg_side.and_then(|b| side_hex(b, bg_light.unwrap_or(b)));
                    match (value, bg) {
                        (Some(v), Some(bg)) => contrast_ratio(&v, &bg)
                            .map(|r| {
                                format!(
                                    "<div class=\"sysc\">Contrast with background {:.1}:1</div>",
                                    (r * 10.0 + 1e-9).trunc() / 10.0
                                )
                            })
                            .unwrap_or_default(),
                        _ => String::new(),
                    }
                };
            let cell = |label: &str, inner: String| {
                format!("<div class=\"syscell\"><div class=\"sysl\">{label}</div>{inner}</div>")
            };
            let bg_light = background.as_ref().map(|(l, _)| l);
            let bg_dark = background.as_ref().map(|(_, d)| d);
            let light_cell = match &c.light {
                SideVal::Hex(v) => cell(
                    "Light",
                    format!(
                        "<div class=\"swatch\" style=\"background:{}\"></div><div class=\"sysv\">{}</div>{}",
                        e(v),
                        e(v),
                        ratio_html(&c.light, bg_light, bg_light)
                    ),
                ),
                SideVal::Text(v) => cell("Light", format!("<div class=\"sysv\">{}</div>", e(v))),
                SideVal::NotSet => cell("Light", "<div class=\"sysv\">not set</div>".to_string()),
                _ => cell("Light", String::new()),
            };
            let dark_cell = match &c.dark {
                SideVal::Hex(v) => cell(
                    "Dark",
                    format!(
                        "<div class=\"swatch\" style=\"background:{}\"></div><div class=\"sysv\">{}</div>{}",
                        e(v),
                        e(v),
                        ratio_html(&c.dark, bg_dark, bg_light)
                    ),
                ),
                SideVal::Text(v) => cell("Dark", format!("<div class=\"sysv\">{}</div>", e(v))),
                SideVal::Same => cell(
                    "Dark",
                    format!(
                        "<div class=\"sysv\">same</div>{}",
                        ratio_html(&SideVal::Same, bg_dark, bg_light)
                    ),
                ),
                SideVal::Unknown => cell("Dark", String::new()),
                SideVal::NotSet => cell("Dark", String::new()),
            };
            let head = if c.name.is_empty() {
                String::new()
            } else {
                format!("<h3>{}</h3>", e(&c.name))
            };
            let note = c
                .note
                .as_ref()
                .map(|n| format!("<p>{}</p>", e(n)))
                .unwrap_or_default();
            html.push_str(&format!(
                "<div class=\"row syscrow\" {attrs} data-key=\"{}\">{head}{note}<div class=\"syscols\">{light_cell}{dark_cell}</div></div>",
                e(&key)
            ));
        }
        html.push_str("</div>");
    }
    if !type_entries.is_empty() || !direction_family.is_empty() {
        html.push_str("<h2 class=\"g\" id=\"sy-type\">Type</h2>");
        let mut rows = String::new();
        let mut used_keys: Vec<String> = Vec::new();
        let mut type_problems: Vec<String> = Vec::new();
        for (ti, m) in type_entries.iter().enumerate() {
            let name =
                opt_string(m.get(yaml_key("name"))).unwrap_or_else(|| format!("Style {}", ti + 1));
            let family = opt_string(m.get(yaml_key("family"))).unwrap_or_default();
            let mut number = |field: &str, lo: f64, hi: f64, open_lo: bool| -> Option<String> {
                match m.get(yaml_key(field)) {
                    None => None,
                    Some(v) => {
                        let n = v.as_f64();
                        let valid = n
                            .map(|n| {
                                n.is_finite() && n <= hi && if open_lo { n > lo } else { n >= lo }
                            })
                            .unwrap_or(false);
                        if valid {
                            Some(value_string(v))
                        } else {
                            type_problems.push(format!(
                                "parts.system.type.{field}: not a number in range: {}",
                                value_string(v)
                            ));
                            None
                        }
                    }
                }
            };
            let size_raw = m.get(yaml_key("size")).map(value_string);
            let weight_raw = m.get(yaml_key("weight")).map(value_string);
            let line_raw = m.get(yaml_key("line")).map(value_string);
            let size = number("size", 1.0, 400.0, false);
            let weight = number("weight", 1.0, 1000.0, false);
            let line = number("line", 0.0, 5.0, true);
            let sample = opt_string(m.get(yaml_key("sample"))).unwrap_or_else(|| name.clone());
            let mut values = Vec::new();
            if !family.is_empty() {
                values.push(family.clone());
            }
            if let Some(v) = &size_raw {
                values.push(format!("{v} px"));
            }
            if let Some(v) = &weight_raw {
                values.push(v.clone());
            }
            if let Some(v) = &line_raw {
                values.push(v.clone());
            }
            let mut style = String::new();
            let families = css_family_list(&family);
            if !families.is_empty() {
                style.push_str(&format!("font-family:{families};"));
            }
            if let Some(v) = &size {
                style.push_str(&format!("font-size:{v}px;"));
            }
            if let Some(v) = &weight {
                style.push_str(&format!("font-weight:{v};"));
            }
            if let Some(v) = &line {
                style.push_str(&format!("line-height:{v};"));
            }
            let base = format!("system-type-{}", file_slug(&name));
            let mut key = base.clone();
            let mut n = 2;
            while used_keys.contains(&key) {
                key = format!("{base}-{n}");
                n += 1;
            }
            used_keys.push(key.clone());
            let data_font = first_named_family(&family)
                .map(|f| format!(" data-font=\"{}\"", e(&f)))
                .unwrap_or_default();
            rows.push_str(&format!(
                "<div class=\"row systrow\" {attrs} data-key=\"{}\"><h3>{}</h3><div class=\"sysv\">{}</div><div class=\"sysample\"{data_font} style=\"{}\">{}</div></div>",
                e(&key),
                e(&name),
                e(values.join(" · ")),
                e(&style),
                e(&sample)
            ));
        }
        if !type_problems.is_empty() {
            ctx.note_site_problems(&type_problems);
            for line in &type_problems {
                rows = format!("<p class=\"note\">{}</p>", e(line)) + &rows;
            }
        }
        if type_entries.is_empty() && !direction_family.is_empty() {
            let cf = css_family_list(&direction_family);
            let data_font = first_named_family(&direction_family)
                .map(|f| format!(" data-font=\"{}\"", e(&f)))
                .unwrap_or_default();
            rows.push_str(&format!(
                "<div class=\"row systrow\" {attrs} data-key=\"system-type-direction\"><div class=\"sysv\">{}</div><div class=\"sysample\"{data_font} style=\"{}\">{}</div></div>",
                e(&direction_family),
                e(format!("font-family:{cf}")),
                e(&direction_family)
            ));
        }
        html.push_str(&rows);
    }
    html
}

fn landing_part(ctx: &BuildCache, s: &Spec, dir: &Path, out: &Path, landing: &Mapping) -> String {
    let locales = string_list(get(s, "market.locales"));
    let dflt = first_locale(s);
    let manual_files = ctx.scan_files(dir, landing.get(yaml_key("shots")), true);
    let generated_urls = manual_files.is_empty() && landing.get(yaml_key("url")).is_some();
    let files = if generated_urls {
        (*ctx.tree(&out.join("shots").join("landing"), true)).clone()
    } else {
        manual_files
    };
    #[derive(Default)]
    struct Group {
        title: String,
        live: bool,
        files: Vec<(PathBuf, u32, String)>,
    }
    let mut groups = BTreeMap::<String, Group>::new();
    for f in files {
        let w = WIDTH_SUFFIX_RE
            .captures(f.file_name().and_then(|x| x.to_str()).unwrap_or_default())
            .and_then(|c| c.get(1).unwrap().as_str().parse::<u32>().ok())
            .unwrap_or(1280);
        let locale = path_locale(ctx, dir, &f, &locales).unwrap_or_else(|| dflt.clone());
        let logical = capture_logical_key(ctx, dir, &f, &locales);
        let generated = logical.starts_with("book/shots/landing/");
        let label = if generated {
            logical
                .trim_start_matches("book/shots/landing/")
                .to_string()
        } else {
            logical.rsplit('/').next().unwrap_or(&logical).to_string()
        };
        let decoded = urlencoding_decode(&label);
        let title = if generated && label != "home" {
            decoded
        } else {
            titleize(&label)
        };
        let g = groups.entry(logical).or_insert_with(|| Group {
            title,
            live: generated_urls && landing.get(yaml_key("site")).is_some(),
            files: vec![],
        });
        g.files.push((f, w, locale));
    }
    let page_rows = groups
        .iter()
        .map(|(logical, g)| {
            let mut fsvec = g.files.clone();
            fsvec.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
            let fs = fsvec
                .iter()
                .map(|(f, w, loc)| {
                    let wide = *w > 500;
                    let (bw, bh) = if wide { (448, 280) } else { (179, 388) };
                    let r = e(ctx.rel_media(out, f));
                    let key = format!("{}#{}", logical, w);
                    fig(
                        "lv",
                        loc,
                        "live",
                        &["live"],
                        &key,
                        format!("<div class=\"tn\" style=\"width:{bw}px;aspect-ratio:{bw}/{bh}\"><img src=\"{r}\" width=\"{w}\" loading=\"lazy\" alt=\"{}\"><a href=\"{r}\" target=\"_blank\" aria-label=\"Open {}\"></a></div><figcaption>{w} px · <a href=\"{r}\" target=\"_blank\">open</a></figcaption>", e(&g.title), e(&g.title)),
                    )
                })
                .join("");
            let live = if g.live {
                " <span class=\"tag\">Live</span>"
            } else {
                ""
            };
            format!("<div class=\"row prow\"><h3>{}{live}</h3><div class=\"fs\">{fs}</div></div>", e(&g.title))
        })
        .join("");
    let page_rows = format!(
        "{page_rows}{}",
        landing_site_rows(ctx, s, dir, out, landing)
    );
    let assets = ctx
        .scan_files(dir, landing.get(yaml_key("assets")), true)
        .iter()
        .map(|f| {
            let r = e(ctx.rel_media(out, f));
            let name = f.file_name().and_then(|x| x.to_str()).unwrap_or("");
            fig("lv", "*", "live", &["live"], &format!("landing-asset-{name}"), format!("<div class=\"tn\" style=\"padding:22px;display:flex;align-items:center;justify-content:center;min-width:120px;min-height:90px\"><img src=\"{r}\" style=\"max-width:180px;max-height:120px\" loading=\"lazy\" alt=\"{}\"><a href=\"{r}\" target=\"_blank\" aria-label=\"Open {}\"></a></div><figcaption>{}</figcaption>", e(name), e(name), e(name)))
        })
        .join("");
    format!(
        "{}<h2 class=\"g\" id=\"l-pages\">Pages</h2>{}<h2 class=\"g\" id=\"l-assets\">Assets</h2><div class=\"row prow\"><h3>Assets</h3><div class=\"fs\">{assets}</div></div>",
        opt_string(landing.get(yaml_key("note"))).map(|n| format!("<p class=\"note\">{}</p>", e(n))).unwrap_or_default(),
        if page_rows.is_empty() { "<p class=\"note\">No landing captures yet.</p>".into() } else { page_rows }
    )
}

fn web_map_part(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    web: &Mapping,
    used_in: Option<&RefCell<UsedInMap>>,
) -> String {
    let maprel = opt_string(web.get(yaml_key("map"))).unwrap_or_default();
    let map_path = dir.join(&maprel);
    if !map_path.exists() {
        return format!(
            "<p class=\"note\">No web map at <code>{}</code>.</p>",
            e(maprel)
        );
    }
    let rows: Vec<serde_json::Value> =
        match serde_json::from_str(&fs::read_to_string(&map_path).unwrap_or_default()) {
            Ok(x) => x,
            Err(_) => {
                return format!(
                    "<p class=\"note\">Could not read <code>{}</code>.</p>",
                    e(maprel)
                )
            }
        };
    let base = opt_string(web.get(yaml_key("base")))
        .map(|b| dir.join(b))
        .unwrap_or_else(|| map_path.parent().unwrap_or(dir).to_path_buf());
    let names = ctx.names(s, dir);
    let renders = Rc::new(Captures::new(
        ctx,
        ctx.scan_files(dir, web.get(yaml_key("shots")), true),
        &names,
    ));
    let now_files = ctx.scan_files(dir, web.get(yaml_key("now")), true);
    let locales: Vec<String> = string_list(get(s, "market.locales"));
    let dflt = first_locale(s);
    let mut now_by_name: HashMap<String, Vec<CaptureIdx>> = HashMap::new();
    for x in capture_index(ctx, dir, &now_files, &locales, &names) {
        let name =
            x.f.file_name()
                .and_then(|x| x.to_str())
                .unwrap_or_default()
                .to_lowercase();
        now_by_name.entry(name).or_default().push(x);
    }
    let configured: Vec<Mapping> = web
        .get(yaml_key("sections"))
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|x| x.as_mapping().cloned())
        .collect();
    let configured = if configured.is_empty() {
        vec![{
            let mut m = Mapping::new();
            m.insert(yaml_key("section"), Value::String("Other".into()));
            m
        }]
    } else {
        configured
    };
    let matches = |sc: &Mapping, screen: &str| {
        let names: Vec<String> = listify(sc.get(yaml_key("screens")))
            .into_iter()
            .map(|x| x.to_lowercase())
            .collect();
        if !names.is_empty() {
            names.contains(&screen.to_string())
        } else {
            file_slug(screen)
                == file_slug(&opt_string(sc.get(yaml_key("section"))).unwrap_or_default())
        }
    };
    let mut sections = configured.clone();
    let unmatched = rows.iter().any(|r| {
        let screen = r
            .get("screen")
            .and_then(|x| x.as_str())
            .unwrap_or("other")
            .to_lowercase();
        !configured.iter().any(|sc| matches(sc, &screen))
    });
    if unmatched
        && !configured.iter().any(|sc| {
            file_slug(&opt_string(sc.get(yaml_key("section"))).unwrap_or_default()) == "other"
        })
    {
        let mut m = Mapping::new();
        m.insert(yaml_key("section"), Value::String("Other".into()));
        sections.push(m);
    }
    let beside = ctx.beside(s, dir);
    let body = sections
        .iter()
        .map(|sc| {
            let secname = opt_string(sc.get(yaml_key("section"))).unwrap_or_else(|| "Section".into());
            let mine: Vec<_> = rows
                .iter()
                .filter(|r| {
                    let screen = r.get("screen").and_then(|x| x.as_str()).unwrap_or("other").to_lowercase();
                    matches(sc, &screen) || (file_slug(&secname) == "other" && !configured.iter().any(|x| matches(x, &screen)))
                })
                .collect();
            let id = format!("w-{}", file_slug(&secname));
            let mut step_rs = String::new();
            if sc.get(yaml_key("steps")).is_some() {
                let mut onebook = web.clone();
                onebook.insert(yaml_key("sections"), Value::Sequence(vec![Value::Mapping(sc.clone())]));
                if let Some(pack) = section_boards(ctx, s, dir, &onebook, &names, Some(&renders)).into_iter().next() {
                    step_rs = render_section_rows(ctx, s, dir, out, &pack.sc, &pack.rows, &pack.steps, &pack.renders, &pack.now, &beside, "w", true, used_in);
                }
            }
            let rs = mine
                .iter()
                .map(|m| {
                    let now = m.get("now").and_then(|x| if x.is_null() { None } else { x.as_str() }).unwrap_or("");
                    let width = web_row_width(m);
                    let narrow = width <= 500;
                    let target = m.get("target").and_then(|x| x.as_str()).map(|x| base.join(x));
                    let target_exists = target.as_ref().map(|x| x.exists()).unwrap_or(false);
                    let target_key = target
                        .as_ref()
                        .map(|t| logical_key_width_and_language(ctx, dir, t, &locales, true));
                    let target_locale = target_key
                        .as_ref()
                        .and_then(|x| x.1.locale.clone())
                        .unwrap_or_else(|| dflt.clone());
                    let key_base = target_key.map(|(key, _)| key).unwrap_or_else(|| if now.is_empty() { "missing".into() } else { now.to_string() });
                    let nf = if now.is_empty() {
                        None
                    } else {
                        let name = now.rsplit('/').next().unwrap_or(now).to_lowercase();
                        let jpg = name.replace(".png", ".jpg");
                        let empty: &[CaptureIdx] = &[];
                        let exact = now_by_name.get(&name).map(Vec::as_slice).unwrap_or(empty);
                        let jpg_form = now_by_name.get(&jpg).map(Vec::as_slice).unwrap_or(empty);
                        let target_match_key = target
                            .as_ref()
                            .filter(|_| target_exists)
                            .map(|t| board_capture_key(ctx, dir, t, &locales));
                        let fits = |x: &CaptureIdx| {
                            target_match_key
                                .as_ref()
                                .is_some_and(|key| named_file_fits(x, key, &target_locale, &dflt))
                        };
                        if target_exists {
                            exact
                                .iter()
                                .find(|x| fits(x))
                                .or_else(|| jpg_form.iter().find(|x| fits(x)))
                                .map(|x| (x.f.clone(), target_locale.clone()))
                        } else {
                            let language_of = |x: &CaptureIdx| {
                                x.loc.clone().unwrap_or_else(|| dflt.clone())
                            };
                            exact.first().or_else(|| jpg_form.first()).map(|x| (x.f.clone(), language_of(x)))
                        }
                    };
                    let nf_locale = nf
                        .as_ref()
                        .map(|x| x.1.clone())
                        .unwrap_or_else(|| dflt.clone());
                    let nf = nf.as_ref().map(|x| x.0.clone());
                    let own_now = if target_exists && nf_locale == target_locale {
                        nf.as_deref()
                    } else {
                        None
                    };
                    let row_locale = if target_exists { target_locale.clone() } else { nf_locale.clone() };
                    let nowfig = if !now.is_empty() {
                        if target_exists {
                            let html = frame_fig(ctx, target.as_ref().unwrap(), "Now", if narrow { 390 } else { 1280 }, if narrow { 844 } else { 800 }, &renders, dir, out, &row_locale, &["live", "board"], &format!("{key_base}#{width}#now"), Some("Now"), None, own_now);
                            html.replacen("<figure class=\"", "<figure class=\"c ", 1)
                        } else if let Some(nf) = nf {
                            shot_fig(ctx, out, &nf, Some(&nf_locale), "live", None, &format!("{key_base}#{width}#now"), !narrow, Some("Now"), Some(&format!("s {} pair", if narrow { "n" } else { "w" })))
                        } else {
                            fig(&format!("s {} pair", if narrow { "n" } else { "w" }), &row_locale, "live", &["live"], &format!("{key_base}#{width}#now"), "<div class=\"sh none\">Not captured here</div><figcaption><b>Now</b></figcaption>".into())
                        }
                    } else {
                        fig(&format!("s {} pair", if narrow { "n" } else { "w" }), &row_locale, "live", &["live"], &format!("{key_base}#{width}#now"), "<div class=\"sh none\">Not on the web yet</div><figcaption><b>Now</b></figcaption>".into())
                    };
                    let targetfig = if target_exists {
                        frame_fig(ctx, target.as_ref().unwrap(), "Target", if narrow { 390 } else { 1280 }, if narrow { 844 } else { 800 }, &renders, dir, out, &row_locale, &["board"], &format!("{key_base}#{width}#target"), Some("Target"), None, None)
                    } else {
                        String::new()
                    };
                    format!(
                        "<div class=\"row prow\"><h3>{}</h3>{}<div class=\"fs\">{nowfig}<span class=\"arr\">→</span>{targetfig}</div></div>",
                        e(m.get("state").and_then(|x| x.as_str()).unwrap_or("")),
                        m.get("note").and_then(|x| x.as_str()).map(|n| format!("<p>{}</p>", e(n))).unwrap_or_default()
                    )
                })
                .join("");
            let grid = format!("{step_rs}{rs}");
            let missing = format!("<div class=\"row surfacemiss\" data-l=\"*\" data-k=\"board\" data-kinds=\"live board store ref\" data-key=\"missing-{id}\"><h3>Not on the web</h3><p>This section has no tile on the web.</p></div>");
            let note = section_note(sc);
            format!("<h2 class=\"g\" id=\"{id}\">{}</h2>{note}{}", e(secname), if !grid.is_empty() { format!("<div class=\"grp\">{grid}</div>") } else { missing })
        })
        .join("");
    format!("<p class=\"note\">Each row: <b>Now</b>, the current build, then <b>Target</b>, the design board. A missing Now falls back to its board.</p>{}{}", nav_for("w", &sections.iter().map(|x| opt_string(x.get(yaml_key("section"))).unwrap_or_default()).collect::<Vec<_>>()), body)
}

fn native_language_name(base: &str) -> Option<&'static str> {
    Some(match base {
        "ar" => "العربية",
        "bn" => "বাংলা",
        "ca" => "Català",
        "cs" => "Čeština",
        "da" => "Dansk",
        "de" => "Deutsch",
        "el" => "Ελληνικά",
        "en" => "English",
        "es" => "Español",
        "fi" => "Suomi",
        "fr" => "Français",
        "gu" => "ગુજરાતી",
        "he" => "עברית",
        "hi" => "हिन्दी",
        "hr" => "Hrvatski",
        "hu" => "Magyar",
        "id" => "Bahasa Indonesia",
        "it" => "Italiano",
        "ja" => "日本語",
        "kn" => "ಕನ್ನಡ",
        "ko" => "한국어",
        "ml" => "മലയാളം",
        "mr" => "मराठी",
        "ms" => "Bahasa Melayu",
        "nb" | "nn" | "no" => "Norsk",
        "nl" => "Nederlands",
        "or" => "ଓଡ଼ିଆ",
        "pa" => "ਪੰਜਾਬੀ",
        "pl" => "Polski",
        "pt" => "Português",
        "ro" => "Română",
        "ru" => "Русский",
        "sk" => "Slovenčina",
        "sl" => "Slovenščina",
        "sv" => "Svenska",
        "ta" => "தமிழ்",
        "te" => "తెలుగు",
        "th" => "ไทย",
        "tr" => "Türkçe",
        "uk" => "Українська",
        "ur" => "اردو",
        "vi" => "Tiếng Việt",
        "zh" => "中文",
        _ => return None,
    })
}

fn locale_region_display(tag: &str) -> Option<String> {
    let region = norm_locale(tag)
        .split('-')
        .skip(1)
        .find(|p| {
            (p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()))
                || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
        })?
        .to_uppercase();
    Some(if region == "GB" { "UK".into() } else { region })
}

/// A language named in itself. When one language stands in the list twice, regional entries
/// carry their region; an unknown language stays its code, never a made-up name.
fn locale_label_once(loc: &str, declared: &[String]) -> String {
    let norm = norm_locale(loc);
    if norm == "zh-hans" {
        return "简体中文".into();
    }
    if norm == "zh-hant" {
        return "繁體中文".into();
    }
    let base = locale_base(&norm);
    let Some(name) = native_language_name(base) else {
        return norm.to_uppercase();
    };
    let same_language = declared
        .iter()
        .filter(|x| locale_base(&norm_locale(x)) == base)
        .count();
    if same_language > 1 && norm != base {
        let disambiguator = locale_region_display(&norm).unwrap_or_else(|| norm.to_uppercase());
        return format!("{name} ({disambiguator})");
    }
    name.to_string()
}

fn locale_label(loc: &str, declared: &[String]) -> String {
    let label = locale_label_once(loc, declared);
    if declared
        .iter()
        .filter(|x| locale_label_once(x, declared) == label)
        .count()
        > 1
    {
        format!("{label} ({})", norm_locale(loc).to_uppercase())
    } else {
        label
    }
}

#[derive(Clone)]
struct StoreTile {
    file: PathBuf,
    key: String,
    id: String,
    shared: bool,
}

struct StoreTiles {
    localized: Vec<Vec<StoreTile>>,
    shared: Vec<StoreTile>,
}

impl StoreTiles {
    fn files_for(&self, locale_index: usize) -> Vec<StoreTile> {
        let mut out = self
            .localized
            .get(locale_index)
            .cloned()
            .unwrap_or_default();
        out.extend(self.shared.iter().cloned());
        out.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.key.cmp(&b.key)));
        out.dedup_by(|a, b| a.file == b.file && a.key == b.key);
        out
    }

    fn has_files(&self, locale_index: usize) -> bool {
        self.localized
            .get(locale_index)
            .map(|x| !x.is_empty())
            .unwrap_or(false)
            || !self.shared.is_empty()
    }

    fn has_elsewhere(&self, locale_index: usize) -> bool {
        self.localized
            .iter()
            .enumerate()
            .any(|(i, files)| i != locale_index && !files.is_empty())
    }
}

fn scan_store_pattern(ctx: &BuildCache, dir: &Path, raw: &str, nested_flat: bool) -> Vec<PathBuf> {
    let mut files = ctx.scan_files(dir, Some(&Value::String(raw.to_string())), true);
    if nested_flat && FLAT_GLOB_RE.is_match(raw) {
        let alt = FLAT_EXT_RE.replace(raw, "**/*.jpg").to_string();
        files.extend(ctx.scan_files(dir, Some(&Value::String(alt)), true));
        files.sort();
        files.dedup();
    }
    files
}

fn store_pattern_base(dir: &Path, pattern: &str) -> String {
    let abs = dir.join(pattern);
    let patstr = abs.to_string_lossy().to_string();
    let magic = patstr
        .find(['*', '?', '{', '}', '[', ']'])
        .unwrap_or(patstr.len());
    if magic < patstr.len() {
        patstr[..magic].to_string()
    } else {
        format!("{}/", abs.parent().unwrap_or(dir).to_string_lossy())
    }
}

fn store_tile(ctx: &BuildCache, dir: &Path, base: &str, file: &Path, shared: bool) -> StoreTile {
    let fs = file.to_string_lossy().replace('\\', "/");
    let key = if let Some(stripped) = fs.strip_prefix(base) {
        stripped.to_string()
    } else {
        file.file_name()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_string()
    };
    StoreTile {
        file: file.to_path_buf(),
        key,
        id: ctx.rel(dir, file).replace('\\', "/"),
        shared,
    }
}

fn store_dir_name(store: &Mapping, loc: &str) -> String {
    obj(store.get(yaml_key("dirs")))
        .and_then(|m| {
            m.iter().find_map(|(k, v)| {
                if value_string(k).eq_ignore_ascii_case(loc) {
                    Some(value_string(v))
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| loc.to_string())
}

/// The files of one store kind per language. A `{locale}` pattern is expanded through
/// `dirs`; a pattern without it is shared and is copied into every language view.
fn store_input_tiles(
    ctx: &BuildCache,
    dir: &Path,
    store: &Mapping,
    input: Option<&Value>,
    locales: &[String],
    nested_flat: bool,
) -> StoreTiles {
    let mut localized = vec![Vec::<StoreTile>::new(); locales.len()];
    let mut shared = Vec::<StoreTile>::new();
    if !store_kind_configured(input) {
        return StoreTiles { localized, shared };
    }
    for raw in listify(input) {
        if raw.contains("{locale}") {
            for (i, loc) in locales.iter().enumerate() {
                let expanded = raw.replace("{locale}", &store_dir_name(store, loc));
                let base = store_pattern_base(dir, &expanded);
                let mut tiles: Vec<_> = scan_store_pattern(ctx, dir, &expanded, nested_flat)
                    .iter()
                    .map(|f| store_tile(ctx, dir, &base, f, false))
                    .collect();
                localized[i].append(&mut tiles);
            }
        } else {
            let base = store_pattern_base(dir, &raw);
            let mut tiles: Vec<_> = scan_store_pattern(ctx, dir, &raw, nested_flat)
                .iter()
                .map(|f| store_tile(ctx, dir, &base, f, true))
                .collect();
            shared.append(&mut tiles);
        }
    }
    for tiles in localized.iter_mut().chain(std::iter::once(&mut shared)) {
        tiles.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.key.cmp(&b.key)));
        tiles.dedup_by(|a, b| a.file == b.file && a.key == b.key && a.shared == b.shared);
    }
    StoreTiles { localized, shared }
}

fn shared_mark(html: String, id: &str) -> String {
    html.replacen(
        " data-k=",
        &format!(" data-shared=\"{}\" data-k=", e(id)),
        1,
    )
}

fn store_frame_tile(
    ctx: &BuildCache,
    out: &Path,
    tile: &StoreTile,
    loc: &str,
    name: &str,
    kind: &str,
) -> String {
    let r = e(ctx.rel_media(out, &tile.file));
    let key_prefix = if kind == "frames" {
        "store".to_string()
    } else {
        format!("store-{kind}")
    };
    let html = format!("<a href=\"{r}\" target=\"_blank\" data-l=\"{}\" data-k=\"store\" data-kinds=\"store\" data-key=\"{}-{}\"><img src=\"{r}\" loading=\"lazy\" alt=\"{} · {}\"></a>", e(loc), e(&key_prefix), e(&tile.key), e(name), e(tile.file.file_name().and_then(|x| x.to_str()).unwrap_or("")));
    if tile.shared {
        shared_mark(html, &format!("{kind}:{}", tile.id))
    } else {
        html
    }
}

fn store_kind_configured(input: Option<&Value>) -> bool {
    match input {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Sequence(xs)) => !xs.is_empty(),
        Some(_) => true,
    }
}

type StoreSizeGroup = (Option<(u32, u32)>, Vec<StoreTile>);

/// One list of store files, grouped by raster size in the order each size first appears.
/// Files whose headers cannot be read form one last group without a size.
fn store_size_groups(tiles: &[StoreTile]) -> Vec<StoreSizeGroup> {
    let mut sized: Vec<((u32, u32), Vec<StoreTile>)> = Vec::new();
    let mut unread = Vec::new();
    for tile in tiles {
        if let Some(size) = raster_size(&tile.file) {
            if let Some((_, group)) = sized.iter_mut().find(|(have, _)| *have == size) {
                group.push(tile.clone());
            } else {
                sized.push((size, vec![tile.clone()]));
            }
        } else {
            unread.push(tile.clone());
        }
    }
    let mut out: Vec<StoreSizeGroup> = sized
        .into_iter()
        .map(|(size, group)| (Some(size), group))
        .collect();
    if !unread.is_empty() {
        out.push((None, unread));
    }
    out
}

fn store_size_note(size: Option<(u32, u32)>) -> String {
    size.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default()
}

fn store_size_id(size: Option<(u32, u32)>) -> String {
    size.map(|(w, h)| format!("{w}x{h}"))
        .unwrap_or_else(|| "unknown-size".into())
}

fn store_grid_class(count: usize, wide: bool) -> &'static str {
    if wide {
        return "asw";
    }
    match count {
        7 => "asf asf7",
        8.. => "asf asf8",
        _ => "asf",
    }
}

fn store_part(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    store: &Mapping,
    allow_compare: bool,
) -> (String, Vec<PanelSet>) {
    let mut locales = string_list(get(s, "market.locales"));
    if locales.is_empty() {
        locales.push(first_locale(s));
    }
    let ccs = countries(s);
    let unlisted: HashSet<String> = listify(store.get(yaml_key("unlisted")))
        .into_iter()
        .map(|x| x.to_lowercase())
        .collect();
    let frames = store_input_tiles(
        ctx,
        dir,
        store,
        store.get(yaml_key("frames")),
        &locales,
        true,
    );
    let large = store_input_tiles(
        ctx,
        dir,
        store,
        store.get(yaml_key("large")),
        &locales,
        false,
    );
    let play = store_input_tiles(
        ctx,
        dir,
        store,
        store.get(yaml_key("play")),
        &locales,
        false,
    );

    let mut panel_sets = Vec::new();
    let mut secs = String::new();
    for (li, loc) in locales.iter().enumerate() {
        let plain_name = locale_label(loc, &locales);
        let suffix = if unlisted.contains(&loc.to_lowercase()) {
            " · no store listing yet"
        } else {
            ""
        };
        let name = format!("{plain_name}{suffix}");
        let frame_groups = store_size_groups(&frames.files_for(li));
        let mut group_cmp_btns = Vec::new();
        let cmp_btn = if allow_compare && !frame_groups.is_empty() {
            let base_id = format!("store-{}", slug(loc));
            let several = frame_groups.len() > 1;
            for (group_index, (size, group)) in frame_groups.iter().enumerate() {
                let set_id = if several {
                    format!("{}-{}", base_id, store_size_id(*size))
                } else {
                    base_id.clone()
                };
                let d = store_dir_name(store, loc);
                let (cc, matched) = country_for_locale(&d, loc, &ccs);
                let panel_name = plain_name.clone();
                let size_note = if several {
                    store_size_note(*size)
                } else {
                    String::new()
                };
                let label = if matched {
                    format!("Store · {panel_name}{size_note}")
                } else {
                    format!(
                        "Store · {panel_name}{size_note} · beside {}",
                        cc.to_uppercase()
                    )
                };
                panel_sets.push(PanelSet {
                    id: set_id.clone(),
                    alias: (several && group_index == 0).then(|| base_id.clone()),
                    label: label.clone(),
                    cc,
                    ad: false,
                    frames: expand_slices(group.iter().map(|tile| tile.file.clone()).collect(), 1),
                });
                group_cmp_btns.push(format!(
                    "<button type=\"button\" class=\"cmpb\" data-cmp=\"{}\" aria-pressed=\"false\" aria-label=\"Compare {}\">+ Compare</button>",
                    e(&set_id),
                    e(&label)
                ));
            }
            if several {
                String::new()
            } else {
                format!("<div class=\"cmp-act\">{}</div>", group_cmp_btns.join(""))
            }
        } else {
            String::new()
        };
        secs.push_str(&format!(
            "<div class=\"sl\" data-l=\"{}\" data-k=\"store\" data-kinds=\"store\" data-key=\"store-block-{}\"><h2 class=\"g\" id=\"as-{}\" data-l=\"{}\" data-k=\"store\" data-kinds=\"store\" data-key=\"store-language-{}\"><bdi>{}</bdi></h2>{cmp_btn}",
            e(loc),
            e(slug(loc)),
            e(loc),
            e(loc),
            e(slug(loc)),
            e(&name)
        ));

        for (kind, heading, missing, empty, tiles) in [
            (
                "frames",
                "Phone frames",
                "No phone frames in this language.",
                "No store frames yet.",
                &frames,
            ),
            (
                "large",
                "Large phone frames",
                "No large phone frames in this language.",
                "No large store frames yet.",
                &large,
            ),
            (
                "play",
                "Google Play",
                "No Google Play assets in this language.",
                "No Google Play assets yet.",
                &play,
            ),
        ] {
            let mine = tiles.files_for(li);
            let any_language = (0..locales.len()).any(|i| tiles.has_files(i));
            if !any_language {
                if store_kind_configured(store.get(yaml_key(kind))) {
                    secs.push_str(&format!("<h4 class=\"sub\">{heading}</h4>"));
                    secs.push_str(&format!(
                        "<p class=\"note\" data-l=\"{}\" data-k=\"store\" data-kinds=\"store\" data-key=\"store-none-{}-{}\">{}</p>",
                        e(loc),
                        e(kind),
                        e(slug(loc)),
                        empty
                    ));
                }
                continue;
            }
            if mine.is_empty() {
                secs.push_str(&format!("<h4 class=\"sub\">{heading}</h4>"));
                if tiles.has_elsewhere(li) {
                    secs.push_str(&format!(
                        "<p class=\"note\" data-l=\"{}\" data-k=\"store\" data-kinds=\"store\" data-key=\"store-empty-{}-{}\">{}</p>",
                        e(loc),
                        e(kind),
                        e(slug(loc)),
                        missing
                    ));
                }
                continue;
            }
            let groups = store_size_groups(&mine);
            let several = groups.len() > 1;
            for (group_index, (size, group)) in groups.into_iter().enumerate() {
                let size_note = if several {
                    store_size_note(size)
                } else {
                    String::new()
                };
                secs.push_str(&format!("<h4 class=\"sub\">{heading}{size_note}</h4>"));
                if kind == "frames" && several {
                    if let Some(button) = group_cmp_btns.get(group_index) {
                        secs.push_str(&format!("<div class=\"cmp-act\">{button}</div>"));
                    }
                }
                let tiles_html = if kind == "play" {
                    group
                        .iter()
                        .map(|tile| {
                            let stem = tile.file.file_stem().and_then(|x| x.to_str()).unwrap_or("");
                            let html = shot_fig(
                                ctx,
                                out,
                                &tile.file,
                                Some(loc),
                                "store",
                                None,
                                &format!("store-play-{}", tile.key),
                                true,
                                Some(&titleize(stem)),
                                None,
                            );
                            if tile.shared {
                                shared_mark(html, &format!("play:{}", tile.id))
                            } else {
                                html
                            }
                        })
                        .join("")
                } else {
                    group
                        .iter()
                        .map(|tile| store_frame_tile(ctx, out, tile, loc, &plain_name, kind))
                        .join("")
                };
                let wide = size.is_some_and(|(w, h)| w > h);
                secs.push_str(&format!(
                    "<div class=\"{}\">{tiles_html}</div>",
                    store_grid_class(group.len(), wide)
                ));
            }
        }
        secs.push_str("</div>");
    }
    let nav = if !locales.is_empty() {
        format!(
            "<div class=\"nav\">{}</div>",
            locales
                .iter()
                .map(|loc| {
                    let label = locale_label(loc, &locales);
                    let suffix = if unlisted.contains(&loc.to_lowercase()) {
                        " · no store listing yet"
                    } else {
                        ""
                    };
                    format!(
                        "<a href=\"#as-{}\"><bdi>{}{}</bdi></a>",
                        e(loc),
                        e(&label),
                        suffix
                    )
                })
                .join("")
        )
    } else {
        String::new()
    };
    (nav + &secs, panel_sets)
}

fn reference_part(
    ctx: &BuildCache,
    s: &Spec,
    dir: &Path,
    out: &Path,
    used_in: &UsedInMap,
) -> String {
    let keys = REFERENCE_CAPTURE_KINDS;
    struct Comp {
        c: Value,
        groups: HashMap<&'static str, Rc<Vec<PathBuf>>>,
        generated: Rc<Vec<PathBuf>>,
        count: usize,
    }
    let mut comps = Vec::new();
    for c in get(s, "competitors")
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
    {
        let mut groups = HashMap::new();
        let caps = obj(prop(Some(&c), "captures"));
        for key in keys {
            let folder = capture_folder(caps, key);
            groups.insert(
                key,
                folder
                    .map(|d| ctx.tree(&dir.join(d), true))
                    .unwrap_or_else(|| Rc::new(vec![])),
            );
        }
        let name = opt_string(prop(Some(&c), "name")).unwrap_or_default();
        let generated = ctx.tree(
            &out.join("shots")
                .join("reference")
                .join(if slug(&name).is_empty() {
                    "competitor".into()
                } else {
                    slug(&name)
                }),
            true,
        );
        let count = groups.values().map(|x| x.len()).sum::<usize>() + generated.len();
        comps.push(Comp {
            c,
            groups,
            generated,
            count,
        });
    }
    comps.retain(|x| x.count > 0);
    comps.sort_by(|a, b| {
        b.count.cmp(&a.count).then_with(|| {
            opt_string(prop(Some(&a.c), "name"))
                .unwrap_or_default()
                .cmp(&opt_string(prop(Some(&b.c), "name")).unwrap_or_default())
        })
    });
    let body = comps
        .iter()
        .map(|comp| {
            let c = &comp.c;
            let name = opt_string(prop(Some(c), "name")).unwrap_or_default();
            let cid = format!("r-{}", file_slug(&name));
            let strip_html = |files: &[PathBuf], wide: bool| {
                format!(
                    "<div class=\"fs\">{}</div>",
                    files.iter().map(|f| {
                        let key = format!("{cid}-{}", ctx.rel(dir, f));
                        let mut html = shot_fig(ctx, out, f, None, "ref", None, &key, wide, Some(&name), None);
                        if let Some(uses) = used_in.get(&ctx.rel(dir, f)) {
                            let links = uses
                                .iter()
                                .map(|(screen, title)| {
                                    format!("<a href=\"#{}\">{}</a>", e(encode_segment(screen)), e(title))
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            html = html.replacen(
                                "</figure>",
                                &format!("<div class=\"xref usedin\">Used in {links}</div></figure>"),
                                1,
                            );
                        }
                        html
                    }).join("")
                )
            };
            let base = out.join("shots").join("reference").join(if slug(&name).is_empty() { "competitor".into() } else { slug(&name) });
            let urlstrip = format!("<div class=\"fs\">{}</div>", comp.generated
                .iter()
                .map(|f| {
                    let w = WIDTH_SUFFIX_RE.captures(f.file_name().and_then(|x| x.to_str()).unwrap_or_default()).and_then(|c| c.get(1).unwrap().as_str().parse::<u32>().ok()).unwrap_or(0);
                    let mut page = ctx.relative_path(&base, f);
                    if let Some(pos) = page.rfind('.') { page.truncate(pos); }
                    page = SIZE_SUFFIX_RE.replace(&page, "").to_string();
                    let decoded = urlencoding_decode(&page);
                    let page = if decoded == "home" { "Home".into() } else { decoded };
                    let caption = format!("{}{}", page, if w > 0 { format!(" · {w} px") } else { String::new() });
                    shot_fig(ctx, out, f, None, "ref", None, &format!("{cid}-{}", ctx.rel(dir, f)), true, Some(&caption), None)
                })
                .join(""));
            let landing_files = comp.groups.get("landing").map(|x| x.as_slice()).unwrap_or(&[]);
            let landing = if !landing_files.is_empty() || !comp.generated.is_empty() {
                format!("<h3 class=\"rs\" id=\"{cid}-landing\">Landing</h3>{}{}", if landing_files.is_empty() { String::new() } else { strip_html(landing_files, true) }, if comp.generated.is_empty() { String::new() } else { urlstrip })
            } else { String::new() };
            let store_files = comp.groups.get("store").map(|x| x.as_slice()).unwrap_or(&[]);
            let store = if store_files.is_empty() { String::new() } else { format!("<h3 class=\"rs\" id=\"{cid}-store\">App Store</h3><div class=\"row\"><h4>Listing screenshots</h4>{}</div>", strip_html(store_files, false)) };
            let onboarding = comp.groups.get("onboarding").map(|x| x.as_slice()).unwrap_or(&[]);
            let product = comp.groups.get("product").map(|x| x.as_slice()).unwrap_or(&[]);
            let app = format!("{}{}", if onboarding.is_empty() { String::new() } else { format!("<h4 class=\"sub\">Onboarding</h4><div class=\"row\">{}</div>", strip_html(onboarding, false)) }, if product.is_empty() { String::new() } else { format!("<h4 class=\"sub\">In the app</h4><div class=\"row\">{}</div>", strip_html(product, false)) });
            format!("<h2 class=\"g\" id=\"{cid}\">{}</h2>{landing}{store}{}", e(name), if app.is_empty() { String::new() } else { format!("<h3 class=\"rs\" id=\"{cid}-app\">Application</h3>{app}") })
        })
        .join("");
    let nav = format!(
        "<div class=\"nav\">{}</div>",
        comps
            .iter()
            .map(|comp| {
                let name = opt_string(prop(Some(&comp.c), "name")).unwrap_or_default();
                format!("<a href=\"#r-{}\">{}</a>", file_slug(&name), e(name))
            })
            .join("")
    );
    format!("<p class=\"note\">Reference, not design: what competitors ship, by competitor.</p>{nav}{body}")
}

const DESIGN_SCRIPT: &str = r##"
// every section collapsible: a heading and what follows it, up to the next heading of its level or above
(() => {
  const lv = h => h.matches("h2.g") ? 1 : h.matches("h3.rs") ? 2 : h.matches("h4.sub") ? 3 : 0;
  const box = (l, head) => { const d = document.createElement("details"); d.className = "c l" + l; d.open = !head.hasAttribute("data-shut");
    const s = document.createElement("summary"); s.appendChild(head); d.appendChild(s); return d; };
  for (const pane of document.querySelectorAll(".pane")) {
    for (const root of [pane, ...pane.querySelectorAll(":scope > .sl")]) {
      const stack = [];
      for (const el of [...root.children]) {
        const l = lv(el);
        if (l) { while (stack.length && stack.at(-1).l >= l) stack.pop(); const d = box(l, el); (stack.at(-1)?.d ?? root).appendChild(d); stack.push({ l, d }); }
        else (stack.at(-1)?.d ?? root).appendChild(el);
      }
    }
    if (!pane.querySelector("details.c")) continue;
    const xa = document.createElement("div"); xa.className = "xa";
    for (const [t, v] of [["Expand all", true], ["Collapse all", false]]) { const b = document.createElement("button"); b.type = "button"; b.textContent = t;
      b.onclick = () => pane.querySelectorAll("details.c").forEach(d => d.open = v); xa.appendChild(b); }
    pane.prepend(xa);
  }
  const PART = { pl: "landing", pm: "mobile", pw: "web", pd: "desktop", pa: "store", pc: "compare", pr: "reference", pi: "icons", ps: "system" };
  const pick = (n, v) => { const i = document.querySelector('input[name="' + CSS.escape(n) + '"][value="' + CSS.escape(v) + '"]'); if (i) i.checked = true; };
  const val = n => document.querySelector('input[name="' + n + '"]:checked')?.value ?? "all";
  const defLoc = val("loc");
  const boxes = [...document.querySelectorAll(".pane .row, .pane details.c")];
  const rowIndex = new Map();
  for (const p of document.querySelectorAll(".pane")) [...p.querySelectorAll(".row")].forEach((r, i) => rowIndex.set(r, i));
  const kinds = a => (a.dataset.kinds || a.dataset.k || "").split(/\s+/).filter(Boolean);
  const decodeTarget = x => { try { return decodeURIComponent(x); } catch { return x; } };
  const tileIndex = new Map();
  for (const a of document.querySelectorAll("[data-key]")) {
    if (!tileIndex.has(a.dataset.key)) tileIndex.set(a.dataset.key, []);
    tileIndex.get(a.dataset.key).push(a);
  }
  const mark = a => {
    a.classList.add("en-fallback");
    if (!a.querySelector(":scope > .fl")) { const chip = document.querySelector('input[name="loc"][value="' + CSS.escape(defLoc) + '"]')?.closest("label")?.textContent.trim(); const fl = document.createElement("span"); fl.className = "fl"; fl.textContent = chip || defLoc.toUpperCase(); a.prepend(fl); }
  };
  const apply = () => {
    const l = val("loc"), k = val("type");
    const kind = a => k === "all" || kinds(a).includes(k);
    const pane = [...document.querySelectorAll(".pane")].find(p => getComputedStyle(p).display !== "none");
    if (!pane) return;
    if (pane.classList.contains("pc")) { level(); return; }
    for (const a of pane.querySelectorAll(".en-fallback")) a.classList.remove("en-fallback");
    if (l === "all" || l === defLoc) {
      for (const a of pane.querySelectorAll("[data-k]")) a.hidden = !((l === "all" || a.dataset.l === l || a.dataset.l === "*") && kind(a));
    } else {
      const items = [...pane.querySelectorAll("[data-k]")];
      const groups = new Map();
      items.forEach((a, i) => {
        const row = a.closest(".row");
        const at = row ? rowIndex.get(row) : -1;
        const key = (a.dataset.key ? at + "|" + a.dataset.key : "") || "solo-" + i;
        if (!groups.has(key)) groups.set(key, []);
        groups.get(key).push(a);
      });
      for (const g of groups.values()) {
        const exact = g.filter(a => (a.dataset.l === l || a.dataset.l === "*") && kind(a));
        const fallback = exact.length ? [] : g.filter(a => a.dataset.l === defLoc && a.dataset.k !== "store" && kind(a));
        for (const a of g) {
          const show = exact.includes(a) || fallback.includes(a);
          a.hidden = !show;
          if (fallback.includes(a)) mark(a);
        }
      }
    }
    if (l === "all") {
      const seenShared = new Set();
      for (const a of pane.querySelectorAll("[data-shared]")) {
        const id = a.dataset.shared;
        if (a.hidden) continue;
        if (seenShared.has(id)) a.hidden = true;
        else seenShared.add(id);
      }
    }
    for (const b of boxes.filter(b => pane.contains(b))) b.hidden = !((b.matches("[data-k]") && !b.hidden) || b.querySelector("[data-k]:not([hidden])"));
    for (const s of pane.querySelectorAll(".arr")) { const p = s.previousElementSibling, n = s.nextElementSibling; s.hidden = !p || p.hidden || !n || n.hidden; }
    for (const a of pane.querySelectorAll('.nav a[href^="#"]')) a.hidden = !!document.getElementById(decodeTarget(a.hash.slice(1)))?.closest("[hidden]");
    level();
  };
  // rows that stand side by side get one height for title and note, so their pictures start on one line; what is under
  // or beside a picture has no say
  const basePads = new WeakMap();
  const level = () => {
    const rows = [...document.querySelectorAll(".grp > .row > .fs")].filter(fs => fs.offsetParent);
    const lines = new Map();
    const at = rows.map(fs => {
      if (!basePads.has(fs)) basePads.set(fs, parseFloat(getComputedStyle(fs).paddingTop) || 0);
      const row = fs.parentElement, top = row.getBoundingClientRect().top;
      if (!lines.has(row.parentElement)) lines.set(row.parentElement, new Map());
      const line = lines.get(row.parentElement), y = Math.round(top), text = fs.getBoundingClientRect().top - top;
      line.set(y, Math.max(line.get(y) ?? 0, text));
      return { fs, line, y, text };
    });
    for (const { fs, line, y, text } of at) {
      const lift = line.get(y) - text;
      const pad = lift > 0 ? lift + basePads.get(fs) + "px" : "";
      if (fs.style.paddingTop !== pad) fs.style.paddingTop = pad;
    }
  };
  // many sections open at once, many pictures load at once: one run per frame
  let frame = 0;
  const soon = () => { frame ||= requestAnimationFrame(() => { frame = 0; level(); keepTo(); }); };
  addEventListener("resize", soon);
  document.addEventListener("toggle", soon, true);
  let keepTarget = null;
  let readerMoveAt = 0, selfScrollAt = 0;
  const markSelfScroll = () => { selfScrollAt = performance.now(); };
  const selfScrolling = () => selfScrollAt > readerMoveAt && performance.now() - selfScrollAt < 250;
  const keepOn = t => { keepTarget = t; };
  const keepTo = () => {
    if (keepTarget?.checkVisibility()) {
      markSelfScroll();
      keepTarget.scrollIntoView({ block: "start" });
    }
  };
  for (const n of ["wheel", "touchstart", "keydown", "mousedown"]) addEventListener(n, () => { keepTarget = null; readerMoveAt = performance.now(); }, { passive: true, capture: true });
  document.addEventListener("load", () => { soon(); keepTo(); }, true);
  document.fonts?.ready.then(() => { soon(); keepTo(); });
  const fb = document.querySelector(".fb");
  if (fb) new ResizeObserver(() => {
    const h = getComputedStyle(fb).position === "sticky" ? Math.ceil(fb.getBoundingClientRect().height) : 0;
    document.documentElement.style.setProperty("--barh", h + "px");
    keepTo();
  }).observe(fb);
  // a type sample claims "not installed" only when its width matches both generic
  // fallbacks: one coincidence is possible, two different-width ones are not
  for (const el of document.querySelectorAll(".sysample[data-font]")) {
    const fam = el.dataset.font;
    const probe = ff => { const p = document.createElement("span"); p.textContent = el.textContent; p.style.cssText = "position:absolute;visibility:hidden;white-space:pre;font-size:" + getComputedStyle(el).fontSize + ";font-family:" + ff; document.body.appendChild(p); const w = p.getBoundingClientRect().width; p.remove(); return w; };
    const q = '"' + fam.replace(/"/g, "") + '"';
    if (probe(q + ",monospace") === probe("monospace") && probe(q + ",serif") === probe("serif")) {
      const d = document.createElement("div");
      d.className = "sysv sysmiss";
      d.textContent = fam + " is not installed here, shown in a substitute";
      el.after(d);
    }
  }
  const hashParams = () => new URLSearchParams(location.hash.includes("=") ? location.hash.slice(1) : "");
  const writeHash = (target, push, y) => {
    const p = hashParams();
    p.set("loc", val("loc"));
    p.set("type", val("type"));
    p.set("part", val("part"));
    if (target) p.set("to", target); else { p.delete("to"); keepTarget = null; }
    const next = "#" + p.toString().replace(/%2C/g, ",");
    if (location.hash === next) return;
    if (push) {
      history.replaceState({ ...(history.state || {}), y: y ?? scrollY }, "");
      history.pushState({ jump: true }, "", next);
    } else {
      history.replaceState(history.state, "", next);
    }
  };
  const PIC = Object.freeze({ CLOSED: "closed", FITTED: "fitted", FULL: "full" });
  const PIC_MOVES = Object.freeze({
    [PIC.CLOSED]: Object.freeze([PIC.FITTED]),
    [PIC.FITTED]: Object.freeze([PIC.FITTED, PIC.FULL, PIC.CLOSED]),
    [PIC.FULL]: Object.freeze([PIC.FULL, PIC.FITTED, PIC.CLOSED]),
  });
  const movePicture = (state, phase) => {
    if (!PIC_MOVES[state.phase]?.includes(phase)) return null;
    const open = state.fitted ?? state.full;
    return {
      phase,
      attempt: state.attempt,
      fitted: phase === PIC.FITTED ? open : null,
      full: phase === PIC.FULL ? open : null,
    };
  };
  let picture = { phase: PIC.CLOSED, attempt: 0, fitted: null, full: null };
  const currentPicture = () => picture.fitted ?? picture.full;
  const picDialog = document.createElement("dialog");
  picDialog.className = "pv";
  picDialog.setAttribute("aria-label", "Picture viewer");
  picDialog.innerHTML = '<div class="pvbar"><div class="pvmeta"><b class="pvname"></b><span class="pvcount"></span></div><div class="pvbtns"><button type="button" data-pv="prev">Previous</button><button type="button" data-pv="next">Next</button><button type="button" data-pv="full" aria-pressed="false">Full size</button><button type="button" data-pv="open">Open file</button><button type="button" data-pv="close">Close</button></div></div><div class="pvstage"><img alt=""></div>';
  document.body.appendChild(picDialog);
  const pvImg = picDialog.querySelector(".pvstage img");
  const pvStage = picDialog.querySelector(".pvstage");
  const pvName = picDialog.querySelector(".pvname");
  const pvCount = picDialog.querySelector(".pvcount");
  const pvButtons = Object.fromEntries([...picDialog.querySelectorAll("[data-pv]")].map(b => [b.dataset.pv, b]));
  const picPathOf = img => (img.getAttribute("src") || "").replace(/^\.\//, "");
  const picFileName = path => {
    const tail = path.split("/").filter(Boolean).pop() || path;
    try { return decodeURIComponent(tail); } catch { return tail; }
  };
  const COMPARE_VIEW_VALUES = new Set(["frames", "header", "search"]);
  const fillHashFilters = p => {
    p.set("loc", val("loc"));
    p.set("type", val("type"));
    p.set("part", val("part"));
  };
  const hashWithPicture = path => {
    const p = hashParams();
    fillHashFilters(p);
    const compareView = p.getAll("view").find(v => COMPARE_VIEW_VALUES.has(v));
    p.delete("view");
    if (compareView) p.append("view", compareView);
    if (path) p.append("view", path);
    return "#" + p.toString().replace(/%2C/g, ",");
  };
  const replacePictureHash = path => {
    const next = hashWithPicture(path);
    if (location.hash === next) return;
    history.replaceState({ ...(history.state || {}), picture: true }, "", next);
  };
  const pushPictureHash = path => {
    const next = hashWithPicture(path);
    if (location.hash === next) return false;
    history.replaceState({ ...(history.state || {}), y: scrollY }, "");
    history.pushState({ picture: true }, "", next);
    return true;
  };
  const rebasePictureLink = path => {
    const baseState = { ...(history.state || {}), y: scrollY };
    delete baseState.picture;
    history.replaceState(baseState, "", hashWithPicture(null));
    history.pushState({ picture: true }, "", hashWithPicture(path));
  };
  const pictureLinkPath = () => {
    if (!location.hash.includes("=")) return null;
    return hashParams().getAll("view").find(v => !COMPARE_VIEW_VALUES.has(v))?.replace(/^\.\//, "") ?? null;
  };
  const visiblePicture = img => !img.closest(".pv") && !img.closest("[hidden]") && img.getClientRects().length > 0;
  const pictureByPath = path => {
    const matches = [...document.querySelectorAll("img")].filter(x => !x.closest(".pv") && picPathOf(x) === path);
    return matches.find(visiblePicture) || matches[0] || null;
  };
  const PIC_ROWS = [".asf", ".asw", ".pano", ".mk-shots", ".mk-strip", ".asc", ".scards", ".icsr", ".row", ".srow", ".mk-row", ".brand", ".c", "figure"];
  const pictureRow = img => {
    for (const sel of PIC_ROWS) {
      const row = img.closest(sel);
      if (row) return row;
    }
    return img.parentElement;
  };
  const rowPictures = img => {
    const row = pictureRow(img);
    return row ? [...row.querySelectorAll("img")].filter(visiblePicture) : [img];
  };
  const hrefForPicture = img => {
    const wrapping = img.closest("a[href]");
    if (wrapping) return wrapping.href;
    const tn = img.closest(".tn");
    const overlay = tn && [...tn.querySelectorAll(":scope > a[href]")].find(a => !a.querySelector("img"));
    return overlay?.href || img.currentSrc || img.src;
  };
  const triggerForPicture = img => {
    const wrapping = img.closest("a[href]");
    if (wrapping) return wrapping;
    const overlay = img.closest(".tn")?.querySelector(":scope > a[href]");
    return overlay ?? img;
  };
  const preparePicture = img => {
    if (img.closest(".pv")) return;
    if (!img.closest("a[href]") && !img.closest(".tn")) img.tabIndex = 0;
  };
  document.querySelectorAll("img").forEach(preparePicture);
  new MutationObserver(records => {
    for (const r of records) for (const n of r.addedNodes) {
      if (n instanceof HTMLImageElement) preparePicture(n);
      else if (n instanceof Element) n.querySelectorAll("img").forEach(preparePicture);
    }
  }).observe(document.body, { childList: true, subtree: true });
  const pictureAt = target => {
    if (!(target instanceof Element) || target.closest(".pv")) return null;
    if (target instanceof HTMLImageElement) return { img: target, href: hrefForPicture(target), trigger: triggerForPicture(target) };
    const a = target.closest("a[href]");
    if (a) {
      const own = a.querySelector("img");
      if (own) return { img: own, href: a.href, trigger: a };
      const tn = a.closest(".tn");
      const base = tn?.querySelector(":scope > img") || tn?.querySelector("img");
      if (base) return { img: base, href: a.href, trigger: a };
    }
    const cell = target.closest(".iccell, .mk-ic");
    const img = cell?.querySelector("img");
    return img ? { img, href: hrefForPicture(img), trigger: img } : null;
  };
  let picLoadAbort = null;
  const updatePictureButtons = () => {
    const cur = currentPicture();
    if (!cur) return;
    const activePrev = document.activeElement === pvButtons.prev;
    const activeNext = document.activeElement === pvButtons.next;
    pvButtons.prev.disabled = cur.index === 0;
    pvButtons.next.disabled = cur.index === cur.items.length - 1;
    pvButtons.full.setAttribute("aria-pressed", String(picture.phase === PIC.FULL));
    if (activePrev && pvButtons.prev.disabled) {
      (pvButtons.next.disabled ? pvButtons.full : pvButtons.next).focus({ preventScroll: true });
    } else if (activeNext && pvButtons.next.disabled) {
      (pvButtons.prev.disabled ? pvButtons.full : pvButtons.prev).focus({ preventScroll: true });
    }
  };
  const fittedPictureWidth = () => {
    const cs = getComputedStyle(pvStage);
    const maxW = Math.max(1, pvStage.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight));
    const maxH = Math.max(1, pvStage.clientHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom));
    const nw = pvImg.naturalWidth || 0, nh = pvImg.naturalHeight || 0;
    if (!nw || !nh) return Math.min(maxW, pvImg.getBoundingClientRect().width || maxW);
    return Math.min(nw, maxW, maxH * nw / nh);
  };
  const sizeFullPicture = fitWidth => {
    const cur = currentPicture();
    const fitted = fitWidth ?? cur?.fitWidth ?? fittedPictureWidth();
    if (cur) cur.fitWidth = fitted;
    const ratio = devicePixelRatio || 1;
    const width = Math.max((pvImg.naturalWidth || 0) / ratio, fitted * 2);
    if (width > 0) pvImg.style.width = width + "px";
  };
  const showPicture = () => {
    const cur = currentPicture();
    if (!cur) return;
    const item = cur.items[cur.index];
    cur.path = picPathOf(item);
    cur.href = hrefForPicture(item);
    cur.name = (item.getAttribute("alt") || "").trim() || picFileName(cur.path);
    cur.fitWidth = null;
    picture.attempt += 1;
    const attempt = picture.attempt;
    picLoadAbort?.abort();
    picLoadAbort = new AbortController();
    pvImg.addEventListener("load", () => {
      if (picture.phase === PIC.CLOSED || picture.attempt !== attempt || currentPicture()?.path !== cur.path) return;
      if (picture.phase === PIC.FULL) sizeFullPicture(fittedPictureWidth());
    }, { signal: picLoadAbort.signal });
    pvImg.style.width = "";
    pvImg.alt = cur.name;
    pvImg.removeAttribute("src");
    pvImg.src = item.getAttribute("src");
    pvName.textContent = cur.name;
    pvCount.textContent = (cur.index + 1) + " of " + cur.items.length;
    picDialog.classList.toggle("full", picture.phase === PIC.FULL);
    pvStage.scrollTo(0, 0);
    if (picture.phase === PIC.FULL && pvImg.naturalWidth) sizeFullPicture(fittedPictureWidth());
    updatePictureButtons();
  };
  const openPicture = (found, push) => {
    const img = found.img ?? found;
    let items = rowPictures(img);
    if (!items.includes(img)) items = [img];
    const index = items.indexOf(img);
    if (index < 0) return false;
    const session = {
      items,
      index,
      origin: found.trigger ?? triggerForPicture(img),
      href: found.href ?? hrefForPicture(img),
      path: picPathOf(img),
      pushed: false,
    };
    if (picture.phase === PIC.CLOSED) {
      const moved = movePicture(picture, PIC.FITTED);
      if (!moved) return false;
      picture = moved;
      picture.fitted = session;
    } else {
      const phase = picture.phase;
      const moved = movePicture(picture, phase);
      if (!moved) return false;
      picture = moved;
      if (phase === PIC.FULL) picture.full = session;
      else picture.fitted = session;
    }
    showPicture();
    if (!picDialog.open) {
      document.documentElement.classList.toggle("pvgutter", innerWidth - document.documentElement.clientWidth > 0);
      document.documentElement.classList.add("pvlock");
      picDialog.showModal();
    }
    if (push) {
      session.pushed = pushPictureHash(session.path);
    } else if (history.state?.picture) {
      session.pushed = true;
    } else {
      rebasePictureLink(session.path);
      session.pushed = true;
    }
    pvButtons.close.focus({ preventScroll: true });
    return true;
  };
  const closePicture = navigate => {
    const cur = currentPicture();
    if (!cur) return;
    const origin = cur.origin;
    const pushed = cur.pushed;
    const moved = movePicture(picture, PIC.CLOSED);
    if (!moved) return;
    picture = moved;
    picLoadAbort?.abort();
    pvImg.removeAttribute("src");
    if (picDialog.open) picDialog.close();
    document.documentElement.classList.remove("pvlock", "pvgutter");
    const path = cur.path;
    setTimeout(() => {
      let back = origin?.isConnected && origin.checkVisibility() ? origin : null;
      if (!back && path) {
        const img = [...document.querySelectorAll("img")].find(x => !x.closest(".pv") && picPathOf(x) === path && visiblePicture(x));
        if (img) back = triggerForPicture(img);
      }
      if (back?.isConnected && back.checkVisibility()) back.focus({ preventScroll: true });
    }, 0);
    if (!navigate) return;
    if (pushed) history.back();
    else {
      const state = { ...(history.state || {}) };
      delete state.picture;
      history.replaceState(state, "", hashWithPicture(null));
    }
  };
  const moveInPicture = delta => {
    const cur = currentPicture();
    if (!cur) return;
    const next = cur.index + delta;
    if (next < 0 || next >= cur.items.length) return;
    cur.index = next;
    showPicture();
    replacePictureHash(cur.path);
    updatePictureButtons();
  };
  const keepClickedPoint = (point, before) => {
    const fx = before.width ? (point.x - before.left) / before.width : .5;
    const fy = before.height ? (point.y - before.top) / before.height : .5;
    const after = pvImg.getBoundingClientRect();
    pvStage.scrollLeft += (after.left + fx * after.width) - point.x;
    pvStage.scrollTop += (after.top + fy * after.height) - point.y;
  };
  const toggleFullPicture = ev => {
    if (!currentPicture()) return;
    const rect = pvImg.getBoundingClientRect();
    const onPicture = ev && ev.clientX >= rect.left && ev.clientX <= rect.right && ev.clientY >= rect.top && ev.clientY <= rect.bottom;
    const point = onPicture ? { x: ev.clientX, y: ev.clientY } : { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
    if (picture.phase === PIC.FITTED) {
      const before = pvImg.getBoundingClientRect();
      const moved = movePicture(picture, PIC.FULL);
      if (!moved) return;
      picture = moved;
      picDialog.classList.add("full");
      sizeFullPicture(before.width);
      updatePictureButtons();
      keepClickedPoint(point, before);
    } else if (picture.phase === PIC.FULL) {
      const moved = movePicture(picture, PIC.FITTED);
      if (!moved) return;
      picture = moved;
      pvImg.style.width = "";
      picDialog.classList.remove("full");
      updatePictureButtons();
      pvStage.scrollTo(0, 0);
    }
  };
  document.addEventListener("click", e => {
    if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    const found = pictureAt(e.target);
    if (!found || !visiblePicture(found.img)) return;
    e.preventDefault();
    e.stopPropagation();
    openPicture(found, true);
  });
  document.addEventListener("keydown", e => {
    if (picture.phase !== PIC.CLOSED || !(e.key === "Enter" || e.key === " ")) return;
    if (!(e.target instanceof HTMLImageElement) || e.target.closest(".pv") || !visiblePicture(e.target)) return;
    e.preventDefault();
    openPicture({ img: e.target, href: hrefForPicture(e.target), trigger: triggerForPicture(e.target) }, true);
  });
  picDialog.addEventListener("cancel", e => {
    e.preventDefault();
    closePicture(true);
  });
  picDialog.addEventListener("close", () => {
    if (picture.phase !== PIC.CLOSED) closePicture(true);
  });
  picDialog.addEventListener("click", e => {
    const act = e.target.closest("[data-pv]")?.dataset.pv;
    if (act === "prev") moveInPicture(-1);
    else if (act === "next") moveInPicture(1);
    else if (act === "full") toggleFullPicture(e);
    else if (act === "open") { const cur = currentPicture(); if (cur) window.open(cur.href, "_blank", "noopener"); }
    else if (act === "close") closePicture(true);
  });
  pvImg.addEventListener("click", e => toggleFullPicture(e));
  picDialog.addEventListener("keydown", e => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    if (e.key === "ArrowLeft") { e.preventDefault(); moveInPicture(-1); }
    else if (e.key === "ArrowRight") { e.preventDefault(); moveInPicture(1); }
  });
  let picTouch = null;
  pvStage.addEventListener("touchstart", e => {
    if (e.touches.length > 1) {
      picTouch = null;
      return;
    }
    const t = e.changedTouches[0];
    picTouch = { id: t.identifier, x: t.clientX, y: t.clientY };
  }, { passive: true });
  pvStage.addEventListener("touchend", e => {
    if (!picTouch || picture.phase !== PIC.FITTED) return;
    const t = [...e.changedTouches].find(x => x.identifier === picTouch.id);
    if (!t) return;
    const dx = t.clientX - picTouch.x, dy = t.clientY - picTouch.y;
    picTouch = null;
    if (Math.abs(dx) > 50 && Math.abs(dx) > Math.abs(dy) * 1.2) moveInPicture(dx < 0 ? 1 : -1);
  }, { passive: true });
  pvStage.addEventListener("touchcancel", () => { picTouch = null; }, { passive: true });
  let pictureLinkTries = 0, pictureLinkLast = null, pictureLinkTimer = 0, pictureLinkDefer = 0;
  const syncPictureLink = () => {
    clearTimeout(pictureLinkTimer);
    const path = pictureLinkPath();
    if (path !== pictureLinkLast) { pictureLinkLast = path; pictureLinkTries = 0; }
    if (!path) {
      if (picture.phase !== PIC.CLOSED) closePicture(false);
      return;
    }
    const cur = currentPicture();
    const currentImg = cur?.items?.[cur.index] ?? null;
    const img = currentImg && cur.path === path && picPathOf(currentImg) === path && visiblePicture(currentImg)
      ? currentImg
      : pictureByPath(path);
    if (img) {
      pictureLinkTries = 0;
      let items = rowPictures(img);
      if (!items.includes(img)) items = [img];
      const sameRow = cur?.path === path && cur.items.length === items.length && cur.items.every((x, i) => x === items[i]);
      if (cur?.path !== path || !sameRow || !history.state?.picture) {
        openPicture({ img, href: hrefForPicture(img) }, false);
      }
      return;
    }
    if (pictureLinkTries++ < 12) pictureLinkTimer = setTimeout(syncPictureLink, 50);
    else if (picture.phase !== PIC.CLOSED) closePicture(false);
  };
  let scrollWrite = 0;
  addEventListener("scroll", () => {
    if (selfScrolling()) return;
    clearTimeout(scrollWrite);
    const href = location.href;
    scrollWrite = setTimeout(() => {
      if (location.href !== href || selfScrolling()) return;
      history.replaceState({ ...(history.state || {}), y: scrollY }, "");
    }, 150);
  }, { passive: true });
  const targets = raw => {
    const byId = raw && document.getElementById(raw);
    if (byId) return [byId];
    return (raw && tileIndex.get(raw)) || [];
  };
  const openDetails = t => { for (let d = t?.closest("details"); d; d = d.parentElement.closest("details")) d.open = true; };
  const shown = xs => xs.find(t => t.checkVisibility());
  const openPart = t => {
    const pane = t?.closest(".pane");
    const cls = pane && [...pane.classList].find(c => PART[c]);
    if (cls) pick("part", PART[cls]);
  };
  let flashAt, flashTimer;
  const flash = t => {
    flashAt?.classList.remove("jumped");
    clearTimeout(flashTimer);
    flashAt = t;
    t.classList.add("jumped");
    flashTimer = setTimeout(() => { t.classList.remove("jumped"); if (flashAt === t) flashAt = null; }, 1800);
  };
  const clearHiddenBy = xs => {
    if (shown(xs)) return;
    const startLoc = val("loc"), startType = val("type");
    const attempt = (loc, type) => {
      pick("loc", loc);
      pick("type", type);
      apply();
      return shown(xs);
    };
    if (startLoc !== "all" && attempt("all", startType)) return;
    if (startType !== "all" && attempt(startLoc, "all")) return;
    if (startLoc !== "all" && startType !== "all" && attempt("all", "all")) return;
    attempt(startLoc, startType);
  };
  const jump = (raw, keep) => {
    keepTarget = null;
    const xs = targets(raw);
    if (!xs.length) return false;
    openPart(xs[0]);
    apply();
    for (const t of xs) openDetails(t);
    clearHiddenBy(xs);
    for (const t of xs) openDetails(t);
    level();
    const target = shown(xs) || xs[0];
    markSelfScroll();
    target.scrollIntoView({ block: "start" });
    flash(target);
    if (keep) keepOn(target);
    return true;
  };
  document.addEventListener("click", e => {
    const a = e.target.closest('a[href^="#"]');
    if (!a) return;
    const coded = a.hash.slice(1);
    if (!coded || coded.includes("=")) return;
    const raw = decodeTarget(coded);
    e.preventDefault();
    const y = scrollY; if (jump(raw, true)) writeHash(raw, true, y);
  });
  const fromHash = (deferPictures = false) => {
    keepTarget = null;
    const h = location.hash.slice(1);
    let target = null;
    if (!h) { pick("loc", defLoc); pick("type", "all"); pick("part", document.querySelector('input[name="part"][checked]')?.value ?? "mobile"); }
    else if (h.includes("=")) { const p = new URLSearchParams(h); p.forEach((v, n) => pick(n, v)); target = p.get("to"); }
    else target = decodeTarget(h);
    apply();
    const y = typeof history.state?.y === "number" ? history.state.y : null;
    if (target && y == null && jump(target, true)) writeHash(target, false);
    else if (y != null) { markSelfScroll(); scrollTo(0, y); }
    if (deferPictures) {
      clearTimeout(pictureLinkDefer);
      pictureLinkDefer = setTimeout(syncPictureLink, 0);
    } else syncPictureLink();
  };
  document.querySelector(".fb").addEventListener("change", () => {
    apply();
    writeHash(null, false);
  });
  let t; addEventListener("error", e => { clearTimeout(t); t = setTimeout(() => { apply(); keepTo(); }, 50); }, true);
  addEventListener("hashchange", () => fromHash(true));
  fromHash();
})();
"##;

const DESIGN_CSS_BASE: &str = r##"
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--ink);font:400 15px/1.5 var(--font,system-ui),system-ui,sans-serif}
.wrap{max-width:1240px;margin:0 auto;padding:28px 16px 80px}h1{font-size:30px;letter-spacing:-.02em;margin:0}.lede{color:var(--muted);max-width:70ch;margin:10px 0 0}.links{display:flex;gap:10px;flex-wrap:wrap;margin-top:16px}.links a{background:var(--surface);border:1px solid var(--hair);border-radius:10px;padding:8px 14px;color:var(--ink);text-decoration:none;font-weight:600;font-size:14px}.brand{display:flex;gap:18px;align-items:center;margin-top:22px;flex-wrap:wrap}.brand figure{margin:0;text-align:center;font-size:12px;color:var(--muted)}.brand img{width:88px;height:88px;border-radius:20px;display:block;box-shadow:0 2px 10px rgba(0,0,0,.15);object-fit:contain}.brand img.mono{background:#E8EDE9}
input[type=radio]{position:absolute;opacity:0}.fb{position:sticky;top:0;z-index:5;background:var(--bg);display:grid;gap:8px;margin:30px 0 0;padding:12px 0;border-bottom:1px solid var(--hair)}@media (max-width:700px){.fb{position:static}}
.fb .f{display:flex;flex-wrap:wrap;gap:6px;align-items:center}.fb .f>span{width:100px;font-size:12px;font-weight:600;color:var(--muted);text-transform:uppercase;letter-spacing:.04em}.fb label{padding:6px 14px;border-radius:10px;font-weight:600;font-size:13px;color:var(--muted);cursor:pointer;border:1px solid var(--hair)}.fb label:has(:checked){background:var(--ink);color:var(--bg);border-color:var(--ink)}.fb label:has(:focus-visible){outline:2px solid var(--accent)}
.pane{display:none}body:has([name=part][value=landing]:checked) .pl,body:has([name=part][value=mobile]:checked) .pm,body:has([name=part][value=web]:checked) .pw,body:has([name=part][value=desktop]:checked) .pd,body:has([name=part][value=store]:checked) .pa,body:has([name=part][value=reference]:checked) .pr,body:has([name=part][value=icons]:checked) .pi,body:has([name=part][value=system]:checked) .ps{display:block}.wrap [hidden]{display:none!important}h2.g,h3.rs,h4.sub,.row,[data-key]{scroll-margin-top:calc(var(--barh,152px) + 8px)}
.nav{display:flex;flex-wrap:wrap;gap:6px 16px;margin:14px 0 4px;font-size:13px;font-weight:600}.nav a{color:var(--accent);text-decoration:none}h2.g{font-size:22px;margin:40px 0 4px;padding-top:8px;border-top:1px solid var(--hair)}.grp{display:flex;flex-wrap:wrap;gap:28px 24px;align-items:flex-start;margin-top:16px}.flowgrp{column-gap:56px}.grp .row{margin:0;max-width:100%}.row{margin-top:22px}.row h3{font-size:14px;margin:0;line-height:1.3}.row p{margin:4px 0 0;color:var(--muted);font-size:12px;line-height:1.4;display:-webkit-box;-webkit-line-clamp:4;-webkit-box-orient:vertical;overflow:hidden}.grp .row>:is(h3,p){width:0;min-width:100%}
.fs{display:flex;gap:16px;flex-wrap:wrap;margin-top:12px;align-items:flex-start}figure{margin:0;position:relative}[data-k]{position:relative}.fl{display:none;unicode-bidi:isolate;position:absolute;z-index:4;top:5px;left:5px;padding:2px 6px;border-radius:6px;background:var(--ink);color:var(--bg);font:700 10px/1.2 system-ui,sans-serif;letter-spacing:.04em}.en-fallback>.fl{display:block}.old,h3 .tag{display:inline-block;margin-left:6px;padding:1px 5px;border:1px solid var(--hair);border-radius:5px;background:var(--surface);color:var(--muted);font-size:9px;font-weight:700;line-height:1.3;vertical-align:1px}
.b .tn{position:relative;width:calc(390px*var(--s));height:calc(844px*var(--s));overflow:hidden;border-radius:14px;border:1px solid var(--hair);background:#fff}.tn img{display:block;max-width:none;position:relative}.tn:has(> img) .nc{visibility:hidden}.tn .nc{position:absolute;inset:0;display:flex;align-items:center;justify-content:center;text-align:center;padding:10px;font-size:12px;color:var(--muted);background:var(--surface)}.b .tn img{transform:scale(var(--s));transform-origin:0 0}.b .tn a{position:absolute;inset:0}.tn a.cap{position:absolute;inset:0;z-index:1;background:#fff}.tn a.cap img{width:100%;height:100%;object-fit:cover;object-position:top;transform:none;margin:0;left:0}.tn a.cap.fit img{object-fit:contain;background:var(--surface)}figure.c:not(:has(a.cap)) figcaption b::after{content:" · board"}.b .tn:hover{outline:2px solid var(--accent)}
.tl{margin-top:4px;font-size:11px;line-height:1.4;color:var(--muted);max-width:min(448px,42vw)}.b .tl{max-width:calc(390px*var(--s))}h3.rs{font-size:17px;margin:26px 0 0}h4.sub,.row h4{font-size:13px;margin:16px 0 0;color:var(--muted);text-transform:uppercase;letter-spacing:.04em}.pr .s.n .sh{width:150px;max-height:325px}.pr .s.w .sh{width:340px;max-height:260px}.pr .s.w figcaption{max-width:340px}.lv .tn{position:relative;overflow:hidden;border-radius:12px;border:1px solid var(--hair);background:#fff}.lv,.lv .tn{max-width:100%}.lv .tn img[width]{width:100%;height:auto}.lv .tn a{position:absolute;inset:0}.lv figcaption a{color:var(--accent)}figcaption{margin-top:6px;font-size:12px;color:var(--muted);max-width:calc(390px*var(--s))}.xref{margin:4px 0 0;color:var(--muted);font-size:12px;line-height:1.4;overflow-wrap:anywhere}.row>p.xref{display:block;-webkit-line-clamp:unset;overflow:visible}.xref a{color:var(--accent);text-decoration:none}
.s .sh{border-radius:12px;border:1px solid var(--hair);overflow:hidden;background:#fff}.s.n .sh{width:200px;max-height:440px;overflow-y:auto}.s.w .sh{width:min(560px,100%);max-height:380px;overflow-y:auto}.s img{display:block;width:100%}.s figcaption{max-width:min(560px,100%)}.s.n figcaption{max-width:200px}.s .xref{max-width:min(560px,100%)}.s.n .xref{max-width:200px}.s span{color:var(--muted)}
bdi{unicode-bidi:isolate}.note{color:var(--muted)}.asf{display:grid;grid-template-columns:repeat(6,minmax(0,1fr));gap:12px;margin-top:8px}.asf7{grid-template-columns:repeat(7,minmax(0,1fr))}.asf8{grid-template-columns:repeat(8,minmax(0,1fr))}.asw{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px;margin-top:8px}.asf img,.asw img{width:100%;display:block;border-radius:14px;border:1px solid var(--hair)}.asc{display:grid;grid-template-columns:61fr 39fr;gap:12px;align-items:start;margin-top:12px}.asc img{width:100%;display:block;border-radius:14px;border:1px solid var(--hair)}.asc figcaption{max-width:none}@media (max-width:900px){.asc{grid-template-columns:1fr}.asf,.asf7,.asf8{grid-template-columns:repeat(3,minmax(0,1fr))}.asw{grid-template-columns:1fr}}.prow{width:100%}.flowrow{width:auto;min-width:0}.prow .fs{flex-wrap:nowrap;align-items:center;overflow-x:auto;padding:2px 2px 8px}.prow .fs>*{flex:none}.pair.w .sh{width:min(440px,40vw);max-width:100%;max-height:280px}.pair.n .sh{width:180px;max-height:390px}.sh.none{display:flex;align-items:center;justify-content:center;height:180px;color:var(--muted);font-size:13px;background:var(--surface)}.arr{font-size:22px;color:var(--muted)}.icstrip{border-radius:10px;border:1px solid var(--hair);padding:10px 12px;margin-top:8px}.icg-l{background:#fff;color:#26272b}.icg-d{background:#14161a;color:#e6e7ea}.icsn{font-size:10px;font-weight:700;letter-spacing:.06em;text-transform:uppercase;opacity:.65;margin-bottom:8px}.icsr{display:flex;gap:14px;align-items:flex-end;overflow-x:auto;padding-bottom:4px}.iccell{display:flex;flex-direction:column;gap:4px;flex:none;align-items:center}.iccell img{display:block;object-fit:contain}.iccap{font-size:11px;opacity:.75}.sysgrid{display:flex;flex-wrap:wrap;gap:16px;margin-top:8px}.sysgrid .syscrow{margin-top:0;flex:1 1 300px;max-width:700px;min-width:min(280px,100%)}.syscols{display:flex;gap:10px;margin-top:8px;flex-wrap:wrap}.syscell{flex:1 1 120px;max-width:320px;border:1px solid var(--hair);border-radius:10px;padding:10px;display:flex;flex-direction:column;gap:6px}.sysl{font-size:10px;font-weight:700;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}.swatch{height:44px;border-radius:7px;border:1px solid var(--hair)}.sysv{font-size:12px;color:var(--muted)}.sysc{font-size:11px;color:var(--muted)}.sysample{margin-top:8px;overflow-wrap:anywhere}.wb .tn{position:relative;width:min(448px,42vw);max-width:100%;aspect-ratio:1280/800;overflow:hidden;border-radius:12px;border:1px solid var(--hair);background:#fff}.wb .tn img{transform:scale(.35);transform-origin:0 0}.wb .tn a{position:absolute;inset:0}.wb .tn img.ph{position:absolute;left:50%;margin-left:-195px;transform:scale(.33);transform-origin:50% 0}@media (max-width:900px){.prow .fs{flex-wrap:wrap}.flowrow{width:100%}}
html.pvlock{overflow:hidden}html.pvlock.pvgutter{scrollbar-gutter:stable}dialog.pv{position:fixed;inset:0;width:100%;height:100vh;max-width:none;max-height:none;margin:0;padding:0;border:0;background:var(--bg);color:var(--ink);display:grid;grid-template-rows:auto 1fr;overflow:hidden}dialog.pv:not([open]){display:none}dialog.pv::backdrop{background:rgba(0,0,0,.58)}.pvbar{display:flex;gap:12px;align-items:center;justify-content:space-between;padding:10px 14px;border-bottom:1px solid var(--hair);background:var(--surface)}.pvmeta{display:flex;gap:10px;align-items:baseline;min-width:0}.pvname{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.pvcount{color:var(--muted);font-size:12px;white-space:nowrap}.pvbtns{display:flex;gap:8px;flex-wrap:wrap;justify-content:flex-end}.pvbtns button{font:600 13px/1 system-ui,sans-serif;color:var(--ink);background:var(--bg);border:1px solid var(--hair);border-radius:8px;padding:8px 10px;cursor:pointer}.pvbtns button:disabled{opacity:.42;cursor:default}.pvbtns button:focus-visible{outline:2px solid var(--accent);outline-offset:2px}.pvstage{min-height:0;display:flex;overflow:auto;padding:16px}.pvstage img{flex:none;margin:auto;max-width:100%;max-height:100%;object-fit:contain;cursor:zoom-in;background:var(--surface)}dialog.pv.full .pvstage img{max-width:none;max-height:none;cursor:zoom-out}.pane img{cursor:zoom-in}.pane a img{cursor:pointer}#cmpd img{cursor:zoom-in}#cmpd a img{cursor:pointer}@media (max-width:700px){.pvbar{align-items:flex-start;padding:8px}.pvbtns{gap:6px}.pvbtns button{padding:7px 8px;font-size:12px}.pvstage{padding:8px}}
details.c>summary{list-style:none;cursor:pointer;display:flex;align-items:baseline;gap:8px}details.c>summary::-webkit-details-marker{display:none}details.c>summary::before{content:"";width:7px;height:7px;border-right:2px solid var(--muted);border-bottom:2px solid var(--muted);transform:translateY(-2px) rotate(-45deg);transition:transform .15s;flex:none;align-self:center}details.c[open]>summary::before{transform:translateY(-3px) rotate(45deg)}details.c>summary>*{margin-bottom:0}details.c>summary>h3,details.c>summary>h4.sub{margin:0}details.c.l2{margin-top:22px}details.c.l3{margin-top:14px}details.c.l1>summary{border-top:1px solid var(--hair);margin-top:40px;padding-top:8px}details.c.l1>summary>h2.g{border-top:0;margin:0;padding:0}.xa{display:flex;gap:8px;margin:14px 0 0}.xa button{font:600 12px/1 system-ui,sans-serif;color:var(--muted);background:var(--surface);border:1px solid var(--hair);border-radius:8px;padding:7px 10px;cursor:pointer}.jumped{outline:2px solid var(--accent);outline-offset:3px;animation:jumpmark 1.8s ease-out}@keyframes jumpmark{0%,70%{outline-color:var(--accent)}100%{outline-color:transparent}}@media (prefers-reduced-motion:reduce){details.c>summary::before{transition:none}.jumped{animation:none}}
"##;

fn design_css(s: &Spec) -> String {
    let colors: Vec<String> = string_list(get(s, "direction.colours"))
        .into_iter()
        .filter(|x| HEX_COLOR_RE.is_match(x.trim()))
        .map(|x| x.trim().to_string())
        .collect();
    let bg = colors.first().map(String::as_str).unwrap_or("#FFFFFF");
    let surface = colors.get(1).map(String::as_str).unwrap_or("#fff");
    let ink = colors.get(2).map(String::as_str).unwrap_or("#171717");
    let muted = colors.get(3).map(String::as_str).unwrap_or("#6B7280");
    let accent = colors.get(4).map(String::as_str).unwrap_or("#404040");
    let font_raw = opt_string(get(s, "direction.type")).unwrap_or_default();
    let font = font_raw
        .split([';', '{', '}'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-'))
        .collect::<String>()
        .trim()
        .to_string();
    format!(
        ":root{{--bg:{bg};--surface:{surface};--ink:{ink};--muted:{muted};--hair:#E7E5E0;--accent:{accent};--s:.46{}}}@media (prefers-color-scheme:dark){{:root{{--bg:#101214;--surface:#191C1F;--ink:#F2F2EF;--muted:#A4A8AD;--hair:#2A2E33;--accent:#D4D4D4;color-scheme:dark}}}}{DESIGN_CSS_BASE}",
        if font.is_empty() { String::new() } else { format!(";--font:'{font}'") }
    )
}

fn design_filters(panes: &[String], s: &Spec) -> String {
    let all = panes.join("");
    let has = |a: &str, v: &str| all.contains(&format!("data-{a}=\"{v}\""));
    let chip = |n: &str, v: &str, t: &str, on: bool| {
        format!(
            "<label><input type=\"radio\" name=\"{n}\" value=\"{}\"{}><bdi>{}</bdi></label>",
            e(v),
            if on { " checked" } else { "" },
            e(t)
        )
    };
    let declared = string_list(get(s, "market.locales"));
    let mut found_order = Vec::<String>::new();
    let mut found_set = HashSet::<String>::new();
    for c in DATA_L_RE.captures_iter(&all) {
        if let Some(m) = c.get(1) {
            let v = m.as_str();
            if found_set.insert(v.to_string()) {
                found_order.push(v.to_string());
            }
        }
    }
    let mut locs = Vec::<String>::new();
    for x in declared.iter().chain(found_order.iter()) {
        if x != "*" && !locs.contains(x) && found_set.contains(x) {
            locs.push(x.clone());
        }
    }
    let lhtml = locs
        .iter()
        .enumerate()
        .map(|(i, x)| chip("loc", x, &locale_label(x, &declared), i == 0))
        .join("")
        + &chip("loc", "all", "All", locs.is_empty());
    let mut khtml = chip("type", "all", "All", true);
    for (k, t) in [
        ("live", "Live capture"),
        ("board", "Board (target)"),
        ("store", "Store frame"),
        ("ref", "Reference"),
    ] {
        if has("k", k) {
            khtml.push_str(&chip("type", k, t, false));
        }
    }
    format!("<div class=\"f\" data-fb=\"loc\"><span>Locale</span>{lhtml}</div><div class=\"f\" data-fb=\"type\"><span>Design type</span>{khtml}</div>")
}

fn design_book_with_cache(s: &Spec, dir: &Path, ctx: &BuildCache) -> String {
    let out = book_dir(dir);
    let detection = detect(s, dir);
    let picked: HashSet<&str> = detection.parts.iter().map(String::as_str).collect();
    let landing = part_obj(s, "landing");
    let mobile = part_obj(s, "mobile");
    let web = part_obj(s, "web");
    let desktop = part_obj(s, "desktop");
    let store = part_obj(s, "store");
    let reference = part_obj(s, "reference");
    let icons = part_shape(s, "icons", ctx);
    let system = part_shape(s, "system", ctx);
    let mut legacy_mobile = None;
    if mobile.is_none() {
        if let Some(screens) = get(s, "screens")
            .and_then(Value::as_sequence)
            .filter(|x| !x.is_empty())
        {
            let mut m = Mapping::new();
            m.insert(yaml_key("sections"), Value::Sequence(screens.clone()));
            legacy_mobile = Some(m);
        }
    }
    let mobile_book: Option<Mapping> = mobile.cloned().or(legacy_mobile);
    let empty_part = |key: &str, label: &str| {
        format!("<p class=\"note\">Detected as {}. Fill <code>parts.{key}</code> in appbook.yaml to build the {} part.</p>", e(detection.kind.as_str()), e(label))
    };
    let has_landing_content = landing
        .map(|x| {
            x.get(yaml_key("url")).is_some()
                || x.get(yaml_key("shots")).is_some()
                || x.get(yaml_key("site")).is_some()
                || x.get(yaml_key("assets")).is_some()
        })
        .unwrap_or(false);
    let has_mobile_content = mobile_book
        .as_ref()
        .map(|x| {
            x.get(yaml_key("sections"))
                .and_then(Value::as_sequence)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
                || x.get(yaml_key("flows"))
                    .and_then(Value::as_sequence)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_web_content = web
        .map(|x| {
            x.get(yaml_key("map")).is_some()
                || x.get(yaml_key("sections"))
                    .and_then(Value::as_sequence)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
                || x.get(yaml_key("flows"))
                    .and_then(Value::as_sequence)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_desktop_content = desktop
        .map(|x| {
            x.get(yaml_key("sections"))
                .and_then(Value::as_sequence)
                .map(|v| !v.is_empty())
                .unwrap_or(false)
                || x.get(yaml_key("flows"))
                    .and_then(Value::as_sequence)
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_store_content = store
        .map(|x| {
            x.get(yaml_key("frames")).is_some()
                || x.get(yaml_key("large")).is_some()
                || x.get(yaml_key("play")).is_some()
        })
        .unwrap_or(false);
    let detected_only = |key: &str, present: bool| !present && picked.contains(key);
    let has_landing = has_landing_content || detected_only("landing", landing.is_some());
    let has_mobile = has_mobile_content || detected_only("mobile", mobile_book.is_some());
    let has_web = has_web_content || detected_only("web", web.is_some());
    let has_desktop = has_desktop_content || detected_only("desktop", desktop.is_some());
    let has_store = has_store_content || detected_only("store", store.is_some());
    let has_reference = reference.is_some() || detected_only("reference", reference.is_some());
    let mut panes = BTreeMap::<&str, String>::new();
    let used_in = RefCell::new(UsedInMap::new());
    let cross_links = reference.is_some().then_some(&used_in);
    if has_landing {
        panes.insert(
            "landing",
            if has_landing_content {
                landing_part(ctx, s, dir, &out, landing.unwrap())
            } else {
                empty_part("landing", "Landing")
            },
        );
    }
    if has_mobile {
        panes.insert(
            "mobile",
            if has_mobile_content {
                board_rows(
                    ctx,
                    s,
                    dir,
                    &out,
                    mobile_book.as_ref().unwrap(),
                    "m",
                    cross_links,
                )
            } else {
                empty_part("mobile", "Mobile app")
            },
        );
    }
    if has_web {
        panes.insert(
            "web",
            if has_web_content {
                if web.unwrap().get(yaml_key("map")).is_some() {
                    web_map_part(ctx, s, dir, &out, web.unwrap(), cross_links)
                } else {
                    board_rows(ctx, s, dir, &out, web.unwrap(), "w", cross_links)
                }
            } else {
                empty_part("web", "Web application")
            },
        );
    }
    if has_desktop {
        panes.insert(
            "desktop",
            if has_desktop_content {
                board_rows(ctx, s, dir, &out, desktop.unwrap(), "d", cross_links)
            } else {
                empty_part("desktop", "Desktop app")
            },
        );
    }
    let has_compare = has_competitors(s);
    let mut store_panel_sets = Vec::new();
    if has_store {
        let store_html = if has_store_content {
            let (html, sets) = store_part(ctx, s, dir, &out, store.unwrap(), has_compare);
            store_panel_sets = sets;
            html
        } else {
            empty_part("store", "App Store & Play")
        };
        panes.insert("store", store_html);
    }
    let mut cmp_data_json = String::new();
    if has_compare {
        let (compare_html, json) = compare_part(ctx, s, dir, &out, &store_panel_sets);
        panes.insert("compare", compare_html);
        cmp_data_json = json;
    }
    if has_reference {
        panes.insert(
            "reference",
            if reference.is_some() {
                reference_part(ctx, s, dir, &out, &used_in.borrow())
            } else {
                empty_part("reference", "Reference")
            },
        );
    }
    if let Some(iconm) = icons.as_ref() {
        panes.insert("icons", icons_part(ctx, dir, &out, iconm));
    }
    if let Some(sysm) = system.as_ref() {
        panes.insert("system", system_part(ctx, s, dir, sysm));
    }
    let order: Vec<(&str, &str, &str)> = [
        ("landing", "Landing", "pl"),
        ("mobile", "Mobile app", "pm"),
        ("web", "Web application", "pw"),
        ("desktop", "Desktop app", "pd"),
        ("store", "App Store & Play", "pa"),
        ("compare", "Compare", "pc"),
        ("reference", "Reference", "pr"),
        ("icons", "Icons", "pi"),
        ("system", "Design system", "ps"),
    ]
    .into_iter()
    .filter(|(k, _, _)| panes.contains_key(k))
    .collect();
    let filters = design_filters(
        &order
            .iter()
            .filter(|(k, _, _)| *k != "compare")
            .filter_map(|(k, _, _)| panes.get(k).cloned())
            .collect::<Vec<_>>(),
        s,
    );
    let checked = if panes.contains_key("mobile") {
        "mobile"
    } else {
        order.first().map(|x| x.0).unwrap_or("mobile")
    };
    let radios = order
        .iter()
        .map(|(k, t, _)| {
            format!(
                "<label><input type=\"radio\" name=\"part\" value=\"{k}\"{}>{t}</label>",
                if *k == checked { " checked" } else { "" }
            )
        })
        .join("");
    let links_in = get(s, "parts.links");
    let link_href = |x: &str| {
        if http_url(x) {
            x.to_string()
        } else {
            href(&ctx.relative_path(&out, &dir.join(x)))
        }
    };
    let links = match links_in {
        Some(Value::Sequence(xs)) => xs
            .iter()
            .filter_map(|x| {
                let label = opt_string(prop(Some(x), "label"))?;
                let hrefv = opt_string(prop(Some(x), "href"))?;
                Some(format!(
                    "<a href=\"{}\" target=\"_blank\">{}</a>",
                    e(link_href(&hrefv)),
                    e(label)
                ))
            })
            .join(""),
        Some(Value::Mapping(m)) => m
            .iter()
            .map(|(k, v)| {
                format!(
                    "<a href=\"{}\" target=\"_blank\">{}</a>",
                    e(link_href(&value_string(v))),
                    e(value_string(k))
                )
            })
            .join(""),
        _ => String::new(),
    };
    let brand = if let Some(brandm) = part_obj(s, "brand") {
        let icons = brandm
            .get(yaml_key("icons"))
            .and_then(Value::as_sequence)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .flat_map(|input| {
                let file = if input.is_string() {
                    opt_string(Some(&input))
                } else {
                    opt_string(prop(Some(&input), "file"))
                };
                file.into_iter()
                    .flat_map(|f| ctx.scan_files(dir, Some(&Value::String(f)), true))
                    .map(|f| {
                        let label = opt_string(prop(Some(&input), "label")).unwrap_or_else(|| {
                            let base = f.file_name().and_then(|x| x.to_str()).unwrap_or("");
                            if base.contains("mono") {
                                "Monochrome".into()
                            } else {
                                titleize(f.file_stem().and_then(|x| x.to_str()).unwrap_or(base))
                            }
                        });
                        let r = e(ctx.rel_media(&out, &f));
                        format!(
                            "<figure><img src=\"{r}\" alt=\"{}\">{}</figure>",
                            e(&label),
                            e(&label)
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .join("");
        if icons.is_empty() {
            String::new()
        } else {
            format!(
                "<div class=\"brand\">{icons}{}</div>",
                opt_string(brandm.get(yaml_key("note")))
                    .map(|n| format!(
                        "<div style=\"font-size:13px;color:var(--muted);max-width:40ch\">{}</div>",
                        e(n)
                    ))
                    .unwrap_or_default()
            )
        }
    } else {
        String::new()
    };
    let pane_html = order
        .iter()
        .map(|(k, _, cls)| {
            format!(
                "<div class=\"pane {cls}\">{}</div>",
                panes.get(k).cloned().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let extra_css = if has_compare {
        format!("{COMPARE_CSS}{COMPARE_PANEL_CSS}")
    } else {
        String::new()
    };
    let panel_html = if has_compare {
        format!(
            "<aside id=\"cmpd\" role=\"region\" aria-label=\"Compare store sets\" hidden></aside><button type=\"button\" id=\"cmpbar\" hidden></button><script type=\"application/json\" id=\"cmp-data\">{cmp_data_json}</script>"
        )
    } else {
        String::new()
    };
    let extra_script = if has_compare {
        COMPARE_PANEL_SCRIPT
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{} design book</title><style>{}{extra_css}</style></head><body><div class=\"wrap\">\n<h1>{} design book</h1><p class=\"lede\">{}</p>{}{}\n<div class=\"fb\">{}<div class=\"f\" data-fb=\"part\"><span>App part</span>{}</div></div>\n{}\n</div>{panel_html}<script>{DESIGN_SCRIPT}{extra_script}</script></body></html>",
        e(opt_string(get(s, "app.name")).unwrap_or_else(|| "App".into())),
        design_css(s),
        e(opt_string(get(s, "app.name")).unwrap_or_else(|| "App".into())),
        e(opt_string(get(s, "app.pitch")).unwrap_or_default()),
        if links.is_empty() { String::new() } else { format!("<div class=\"links\">{links}</div>") },
        brand,
        filters,
        radios,
        pane_html
    )
}

pub fn design_book(s: &Spec, dir: &Path) -> String {
    let ctx = BuildCache::new();
    design_book_with_cache(s, dir, &ctx)
}

pub struct BuildReport {
    pub out: PathBuf,
    pub older_than_board: usize,
    pub problems: Vec<String>,
}

pub fn older_than_board_line(count: usize) -> String {
    if count == 1 {
        "1 picture older than its source".into()
    } else {
        format!("{count} pictures older than their source")
    }
}

pub fn build_report(s: &Spec, dir: &Path) -> BuildReport {
    let out = book_dir(dir);
    let _ = fs::create_dir_all(&out);
    let _ = fs::write(out.join("compare.html"), compare_book(s, dir));
    let ctx = BuildCache::new();
    let _ = fs::write(
        out.join("design.html"),
        design_book_with_cache(s, dir, &ctx),
    );
    let problems = ctx.site_problems.borrow().clone();
    BuildReport {
        out,
        older_than_board: ctx.stale_count(),
        problems,
    }
}

pub fn build(s: &Spec, dir: &Path) -> PathBuf {
    build_report(s, dir).out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn html_board(path: &Path) {
        write(
            path,
            "<!doctype html><html><head><title>Screen</title></head><body></body></html>",
        );
    }

    fn assert_capture_match(
        locales: &[&str],
        boards: &[&str],
        capture: &str,
        board: &str,
        expected: Option<((u8, u8), Option<&str>)>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for board in boards {
            html_board(&root.join("boards").join(board));
        }
        write(&root.join("now").join(capture), "capture");
        let market = if locales.is_empty() {
            String::new()
        } else {
            format!("market:\n  locales: [{}]\n", locales.join(", "))
        };
        let spec: Spec = serde_norway::from_str(&format!(
            "{market}parts:\n  mobile:\n    sections:\n      - section: Main\n        boards: boards\n"
        ))
        .unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, root);
        let capture_file = root.join("now").join(capture);
        let captures = capture_index(&ctx, root, &[capture_file], &names.locales, &names);
        let indexed = captures.first().unwrap();
        let key = board_capture_key(&ctx, root, &root.join("boards").join(board), &names.locales);
        let expected = expected.map(|(rank, language)| (rank, language.map(str::to_string)));
        assert_eq!(
            capture_match(indexed, &key),
            expected,
            "capture {capture}, board {board}, locales {locales:?}"
        );
    }

    fn board_tile<'a>(html: &'a str, board: &str) -> &'a str {
        let marker = format!("href=\"../{board}\"");
        let start = html
            .find(&marker)
            .unwrap_or_else(|| panic!("{board} is not in the book"));
        let end = html[start..]
            .find("</figure>")
            .map(|x| start + x)
            .unwrap_or(html.len());
        &html[start..end]
    }

    fn board_image(html: &str, board: &str) -> String {
        let marker = format!("href=\"../{board}\"");
        let link = html
            .find(&marker)
            .unwrap_or_else(|| panic!("{board} is not in the book"));
        let img = html[..link]
            .rfind("<img src=\"")
            .unwrap_or_else(|| panic!("{board} has no board image"))
            + 10;
        html[img..img + html[img..].find('"').unwrap()].to_string()
    }

    #[test]
    fn capture_match_decides_prefix_language_per_capture_board_pair() {
        struct Case {
            locales: &'static [&'static str],
            boards: &'static [&'static str],
            capture: &'static str,
            board: &'static str,
            expected: Option<((u8, u8), Option<&'static str>)>,
        }
        let cases = [
            // Exact names first; a capture named exactly like a board has no prefixes.
            Case {
                locales: &["en", "no"],
                boards: &["no-results.html"],
                capture: "no-results-390.jpg",
                board: "no-results.html",
                expected: Some(((0, 0), None)),
            },
            Case {
                locales: &["en", "no"],
                boards: &["no-results.html", "results.html"],
                capture: "no-results-390.jpg",
                board: "results.html",
                expected: Some(((3, 0), Some("no"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["de-home.html", "home.html", "de/home.html"],
                capture: "de-home-390.jpg",
                board: "de/home.html",
                expected: Some(((3, 0), Some("de"))),
            },
            // Exact logical names and prefix rests.
            Case {
                locales: &["en", "no"],
                boards: &["01-no-results.html", "results.html"],
                capture: "no-results-390.jpg",
                board: "results.html",
                expected: Some(((1, 1), Some("no"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["01-de-escalate.html", "escalate.html"],
                capture: "de-escalate-390.jpg",
                board: "escalate.html",
                expected: Some(((1, 1), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html", "switch-de-home.html"],
                capture: "de-home-390.jpg",
                board: "de/home.html",
                expected: Some(((1, 1), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html"],
                capture: "home-de-390.jpg",
                board: "de/home.html",
                expected: Some(((1, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home-dark.html", "de/home-dark.html"],
                capture: "de-home-dark-390.jpg",
                board: "de/home-dark.html",
                expected: Some(((1, 1), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["at-home.html", "de/at-home.html"],
                capture: "de-at-home-390.jpg",
                board: "de/at-home.html",
                expected: Some(((1, 1), Some("de"))),
            },
            // Board tails: the whole capture name first, a prefix rest immediately after it.
            Case {
                locales: &["en", "no"],
                boards: &["01-no-results.html", "results.html"],
                capture: "no-results-390.jpg",
                board: "01-no-results.html",
                expected: Some(((2, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["01-de-escalate.html", "escalate.html"],
                capture: "de-escalate-390.jpg",
                board: "01-de-escalate.html",
                expected: Some(((2, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["01-home.html", "de/01-home.html"],
                capture: "de-home-390.jpg",
                board: "de/01-home.html",
                expected: Some(((2, 1), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["01-home.html", "de/01-home.html"],
                capture: "home-390.jpg",
                board: "de/01-home.html",
                expected: Some(((2, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html", "switch-de-home.html"],
                capture: "de-home-390.jpg",
                board: "switch-de-home.html",
                expected: Some(((2, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html", "01-de-home.html"],
                capture: "de-home-390.jpg",
                board: "01-de-home.html",
                expected: Some(((2, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["app-home.html"],
                capture: "de-home-390.jpg",
                board: "app-home.html",
                expected: Some(((2, 1), Some("de"))),
            },
            // Suffixed captures use the stem in tail ranks.
            Case {
                locales: &["en", "de"],
                boards: &["01-home.html", "01-home-de.html"],
                capture: "home-de-390.jpg",
                board: "01-home-de.html",
                expected: Some(((2, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["01-home.html", "de/01-home.html"],
                capture: "home-de-390.jpg",
                board: "de/01-home.html",
                expected: Some(((2, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html"],
                capture: "de-new-home-de-390.jpg",
                board: "de/home.html",
                expected: Some(((3, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html"],
                capture: "new-home-de-390.jpg",
                board: "de/home.html",
                expected: Some(((4, 0), Some("de"))),
            },
            Case {
                locales: &["en", "no"],
                boards: &["no.html"],
                capture: "say-no-390.jpg",
                board: "no.html",
                expected: Some(((4, 0), Some("no"))),
            },
            // Loose capture tails, including normalised underscore spellings.
            Case {
                locales: &["en", "de"],
                boards: &["home.html"],
                capture: "de-new-home-390.jpg",
                board: "home.html",
                expected: Some(((3, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html"],
                capture: "de_new-home-390.jpg",
                board: "home.html",
                expected: Some(((3, 0), Some("de"))),
            },
            Case {
                locales: &["en", "pt-BR"],
                boards: &["home.html"],
                capture: "pt_br_new-home-390.jpg",
                board: "home.html",
                expected: Some(((3, 0), Some("pt-BR"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html"],
                capture: "fr-home-390.jpg",
                board: "home.html",
                expected: Some(((4, 0), None)),
            },
            Case {
                locales: &["en", "de"],
                boards: &["plan.html", "de/plan.html"],
                capture: "de-plan-390.jpg",
                board: "de/plan.html",
                expected: Some(((1, 1), Some("de"))),
            },
            Case {
                locales: &["en", "de-DE"],
                boards: &["home.html", "de/home.html"],
                capture: "de-home-390.jpg",
                board: "de/home.html",
                expected: Some(((1, 1), Some("de-DE"))),
            },
            Case {
                locales: &["en", "de-DE"],
                boards: &["home.html"],
                capture: "de-new-home-390.jpg",
                board: "home.html",
                expected: Some(((3, 0), Some("de-DE"))),
            },
            Case {
                locales: &["en", "de-DE"],
                boards: &["home.html", "de/home.html"],
                capture: "home-de-390.jpg",
                board: "de/home.html",
                expected: Some(((1, 0), Some("de-DE"))),
            },
            Case {
                locales: &[],
                boards: &["home.html"],
                capture: "fr-home-390.jpg",
                board: "home.html",
                expected: Some(((4, 0), None)),
            },
            Case {
                locales: &[],
                boards: &["home.html"],
                capture: "de-home-390.jpg",
                board: "home.html",
                expected: Some(((4, 0), None)),
            },
            // The web-map findings: no fit on the named target, prefix language on the unrelated board.
            Case {
                locales: &["en", "no"],
                boards: &["search.html", "search-results.html"],
                capture: "no-results-390.jpg",
                board: "search.html",
                expected: None,
            },
            Case {
                locales: &["en", "no"],
                boards: &["search.html", "search-results.html"],
                capture: "no-results-390.jpg",
                board: "search-results.html",
                expected: Some(((2, 1), Some("no"))),
            },
            Case {
                locales: &["en", "no"],
                boards: &["home.html", "flash-cards.html"],
                capture: "no-cards-390.jpg",
                board: "home.html",
                expected: None,
            },
            Case {
                locales: &["en", "no"],
                boards: &["home.html", "flash-cards.html"],
                capture: "no-cards-390.jpg",
                board: "flash-cards.html",
                expected: Some(((2, 1), Some("no"))),
            },
            Case {
                locales: &["en", "no"],
                boards: &["home.html", "cards.html"],
                capture: "no-cards-390.jpg",
                board: "cards.html",
                expected: Some(((1, 1), Some("no"))),
            },
            // Folder and suffix facts stay file facts.
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html"],
                capture: "de/home-390.jpg",
                board: "de/home.html",
                expected: Some(((0, 0), Some("de"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home.html", "de/home.html"],
                capture: "en/home-390.jpg",
                board: "de/home.html",
                expected: Some(((0, 0), Some("en"))),
            },
            Case {
                locales: &["en", "de"],
                boards: &["home-de.html"],
                capture: "home-de.html-390.jpg",
                board: "home-de.html",
                expected: Some(((0, 0), Some("de"))),
            },
        ];
        for case in cases {
            assert_capture_match(
                case.locales,
                case.boards,
                case.capture,
                case.board,
                case.expected,
            );
        }
    }

    #[test]
    fn language_folder_boards_share_one_row_and_undeclared_folders_stay_plain() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/en/paywall.html"));
        html_board(&root.join("boards/de/paywall.html"));
        html_board(&root.join("boards/deutsch/other.html"));
        let spec: Spec = serde_norway::from_str(
            r#"
app:
  name: Demo
market:
  locales: [en, de]
parts:
  mobile:
    sections:
      - section: Main
        boards: boards/*/*.html
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(d.matches("<div class=\"row\"><h3>Paywall</h3>").count(), 1);
        assert_eq!(d.matches("data-key=\"boards/paywall\"").count(), 2);
        assert!(d.contains(
            "data-l=\"en\" data-k=\"board\" data-kinds=\"board\" data-key=\"boards/paywall\""
        ));
        assert!(d.contains(
            "data-l=\"de\" data-k=\"board\" data-kinds=\"board\" data-key=\"boards/paywall\""
        ));
        assert!(d.contains(
            "data-l=\"en\" data-k=\"board\" data-kinds=\"board\" data-key=\"boards/deutsch/other\""
        ));
        assert!(d.contains("Paywall · Deutsch"));
        assert!(!d.contains("Paywall · de<"));
    }

    #[test]
    fn language_rule_suffix_wins_then_nearest_folder_with_exact_before_base() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = BuildCache::new();
        let locales = vec![
            "en".to_string(),
            "de".to_string(),
            "de-DE".to_string(),
            "fr".to_string(),
        ];
        html_board(&root.join("boards/de/paywall-fr.html"));
        assert_eq!(
            path_language(
                &ctx,
                root,
                &root.join("boards/de/paywall-fr.html"),
                &locales
            )
            .locale,
            Some("fr".into())
        );
        assert_eq!(
            path_language(
                &ctx,
                root,
                &root.join("boards/outer/de/inner/paywall.html"),
                &locales
            )
            .locale,
            Some("de".into())
        );
        assert_eq!(
            path_language(
                &ctx,
                root,
                &root.join("boards/de-DE/paywall.html"),
                &locales
            )
            .locale,
            Some("de-DE".into())
        );
        let regional_only = vec!["en".to_string(), "de-DE".to_string()];
        assert_eq!(
            path_language(
                &ctx,
                root,
                &root.join("boards/de/paywall.html"),
                &regional_only
            )
            .locale,
            Some("de-DE".into())
        );
        assert_eq!(
            path_language(
                &ctx,
                root,
                &root.join("boards/deutsch/paywall.html"),
                &regional_only
            )
            .locale,
            None
        );
    }

    #[test]
    fn suffix_only_yaml_still_groups_locale_variants_in_one_row() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/paywall.html"));
        html_board(&root.join("boards/paywall-de.html"));
        write(&root.join("shots/paywall-390.jpg"), "en");
        write(&root.join("shots/paywall-de-390.jpg"), "de");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let ctx = BuildCache::new();
        let d = design_book_with_cache(&spec, root, &ctx);
        assert_eq!(d.matches("<div class=\"row\">").count(), 1);
        assert_eq!(d.matches("data-key=\"boards/paywall\"").count(), 2);
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        let english = root.join("shots/paywall-390.jpg");
        let german = root.join("shots/paywall-de-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/paywall.html"), 390),
            Some(english.as_path())
        );
        assert_eq!(
            caps.of(&ctx, &root.join("boards/paywall-de.html"), 390),
            Some(german.as_path())
        );
    }

    #[test]
    fn captures_of_another_language_never_fit_a_board() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/en/paywall.html"));
        html_board(&root.join("boards/de/paywall.html"));
        write(&root.join("shots/de/paywall-390.jpg"), "de");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*/*.html\n",
        )
        .unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        assert_eq!(
            caps.of(&ctx, &root.join("boards/en/paywall.html"), 390),
            None
        );
        let de_capture = root.join("shots/de/paywall-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/de/paywall.html"), 390),
            Some(de_capture.as_path())
        );
    }

    #[test]
    fn capture_names_may_use_suffix_or_legacy_prefix_without_crossing_languages() {
        for capture_name in ["paywall-de-390.jpg", "de-paywall-390.jpg"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join("boards/en/paywall.html"));
            html_board(&root.join("boards/de/paywall.html"));
            write(&root.join("shots").join(capture_name), "de");
            let spec: Spec = serde_norway::from_str(
                "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*/*.html\n",
            )
            .unwrap();
            let ctx = BuildCache::new();
            let names = Names::new(&ctx, &spec, root);
            let files = scan_files(root, Some(&Value::String("shots".into())), true);
            let caps = Captures::new(&ctx, files, &names);
            assert_eq!(
                caps.of(&ctx, &root.join("boards/en/paywall.html"), 390),
                None,
                "{capture_name} fitted the English board"
            );
            let de_capture = root.join("shots").join(capture_name);
            assert_eq!(
                caps.of(&ctx, &root.join("boards/de/paywall.html"), 390),
                Some(de_capture.as_path()),
                "{capture_name} did not fit the German board"
            );
        }
    }

    #[test]
    fn locale_endings_after_short_words_group_rows_and_fit_captures() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in [
            "paywall-pro.html",
            "paywall-pro-de.html",
            "log-in.html",
            "log-in-de.html",
            "at-home.html",
            "at-home-de.html",
        ] {
            html_board(&root.join("boards").join(name));
        }
        write(&root.join("shots/paywall-pro-de-390.jpg"), "de");
        write(&root.join("shots/de-at-home-390.jpg"), "de");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de-DE]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let ctx = BuildCache::new();
        let d = design_book_with_cache(&spec, root, &ctx);
        for key in ["boards/paywall-pro", "boards/log-in", "boards/at-home"] {
            let needle = format!("data-key=\"{key}\"");
            assert_eq!(d.matches(needle.as_str()).count(), 2, "{key}");
            let suffixed = format!("data-key=\"{key}-de\"");
            assert!(!d.contains(suffixed.as_str()), "{key}-de");
        }
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        for (board, capture) in [
            ("boards/paywall-pro-de.html", "shots/paywall-pro-de-390.jpg"),
            ("boards/at-home-de.html", "shots/de-at-home-390.jpg"),
        ] {
            let capture = root.join(capture);
            assert_eq!(
                caps.of(&ctx, &root.join(board), 390),
                Some(capture.as_path()),
                "{capture:?} did not fit {board}"
            );
        }
    }

    #[test]
    fn an_exact_board_name_wins_over_a_locale_looking_capture_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/no-results.html"));
        html_board(&root.join("boards/no/results.html"));
        write(&root.join("shots/no-results-390.jpg"), "capture");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, no]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: [boards/no-results.html, boards/no/results.html]\n",
        )
        .unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        let capture = root.join("shots/no-results-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/no-results.html"), 390),
            Some(capture.as_path())
        );
        assert_eq!(
            caps.of(&ctx, &root.join("boards/no/results.html"), 390),
            None
        );
    }

    #[test]
    fn another_region_is_not_the_declared_regional_locale() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = BuildCache::new();
        let locales = vec!["en".to_string(), "pt-PT".to_string()];
        let brazilian = root.join("boards/pt-BR/plan.html");
        html_board(&brazilian);
        assert_eq!(path_language(&ctx, root, &brazilian, &locales).locale, None);
        assert_eq!(
            logical_key(&ctx, root, &brazilian, &locales),
            "boards/pt-BR/plan"
        );
        assert_eq!(
            match_locale_token("pt", &locales),
            Some("pt-PT".to_string())
        );
        assert_eq!(match_locale_token("pt-BR", &locales), None);
        let zh_hans_only = vec!["zh-Hans".to_string()];
        assert_eq!(match_locale_token("zh-TW", &zh_hans_only), None);
        assert_eq!(
            match_locale_token("zh", &zh_hans_only),
            Some("zh-Hans".to_string())
        );
        let en_gb_only = vec!["en-GB".to_string()];
        assert_eq!(match_locale_token("en-US", &en_gb_only), None);
    }

    #[test]
    fn width_and_locale_suffixes_share_one_logical_key_rule() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = BuildCache::new();
        let locales = vec!["en".to_string(), "de".to_string()];
        let german = root.join("boards/home-de-390.html");
        let plain = root.join("boards/home-390.html");
        html_board(&german);
        html_board(&plain);
        assert_eq!(
            logical_key(&ctx, root, &german, &locales),
            logical_key(&ctx, root, &plain, &locales)
        );
        assert_eq!(
            logical_key(&ctx, root, &german, &locales),
            "boards/home-390"
        );
        assert_eq!(
            capture_logical_key(&ctx, root, &root.join("shots/home-de-390.jpg"), &locales),
            "shots/home"
        );
    }

    #[test]
    fn landing_captures_use_suffix_and_folder_but_no_locale_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("landing/works-1280.jpg"), "en");
        write(&root.join("landing/it-works-1280.jpg"), "not italian");
        write(&root.join("landing/home-1280.jpg"), "en");
        write(&root.join("landing/home-it-1280.jpg"), "it");
        let spec: Spec = serde_norway::from_str(
            "market:
  locales: [en, it]
parts:
  landing:
    shots: landing/*.jpg
",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(d.matches("data-key=\"landing/works#1280\"").count(), 1);
        assert_eq!(d.matches("data-key=\"landing/it-works#1280\"").count(), 1);
        assert_eq!(d.matches("data-key=\"landing/home#1280\"").count(), 2);
        assert_eq!(d.matches("data-l=\"it\" data-k=\"live\"").count(), 1);
    }

    #[test]
    fn landing_site_pages_use_titles_languages_and_both_widths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("site/index.html"),
            "<!doctype html><title>Home sweet | Demo</title><meta name=\"description\" content=\"The front door.\"><p>home</p>",
        );
        write(
            &root.join("site/pricing/index.html"),
            "<!doctype html><title>Pricing | Demo</title><meta name=\"description\" content=\"What it costs.\"><p>pricing</p>",
        );
        write(
            &root.join("site/de/pricing/index.html"),
            "<!doctype html><title>Preise | Demo</title><p>preise</p>",
        );
        write(&root.join("site/plain/index.html"), "<p>plain</p>");
        write(&root.join("site/assets/site.css"), "body{}");
        for rel in [
            "index.html",
            "pricing/index.html",
            "de/pricing/index.html",
            "plain/index.html",
        ] {
            for w in [390, 1280] {
                write(&site_shot_path(&root.join("book"), rel, w), "jpg");
            }
        }
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nmarket:\n  locales: [en, de]\nparts:\n  landing:\n    site: site\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(
            d.contains("<h3>Home sweet</h3><p>The front door.</p>"),
            "home title/note missing"
        );
        assert!(
            d.contains("<h3>Pricing</h3><p>What it costs.</p>"),
            "pricing title/note missing"
        );
        assert!(
            d.contains("<h3>plain/index.html</h3>"),
            "path fallback missing"
        );
        assert_eq!(d.matches("data-key=\"site/pricing/index#390\"").count(), 2);
        assert_eq!(d.matches("data-key=\"site/pricing/index#1280\"").count(), 2);
        assert!(d.contains(
            "data-l=\"de\" data-k=\"live\" data-kinds=\"live\" data-key=\"site/pricing/index#390\""
        ));
        assert!(d.contains("src=\"./shots/site/pricing-390.jpg\""));
        assert!(d.contains("src=\"./shots/site/de/pricing-1280.jpg\""));
        assert!(d.contains("src=\"./shots/site/index.html-390.jpg\""));
    }

    #[test]
    fn landing_site_captures_say_when_they_are_missing_or_old() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("site/index.html"),
            "<title>Home</title><p>home</p>",
        );
        write(&root.join("site/assets/site.css"), "body{}");
        write(
            &site_shot_path(&root.join("book"), "index.html", 390),
            "jpg",
        );
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        fs::OpenOptions::new()
            .write(true)
            .open(root.join("site/assets/site.css"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en]\nparts:\n  landing:\n    site: site\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("Older than its page"), "stale mark missing");
        assert!(d.contains("Page files:"), "stale mark times missing");
        assert!(
            d.contains("data-key=\"site/index#1280\""),
            "the missing 1280 px capture has no figure"
        );
    }

    #[test]
    fn without_app_name_strips_the_name_at_start_and_end_but_not_inside_a_word() {
        assert_eq!(
            without_app_name("Mealmark — Pricing", "Mealmark"),
            Some("Pricing".to_string())
        );
        assert_eq!(
            without_app_name("Pricing — Mealmark", "Mealmark"),
            Some("Pricing".to_string())
        );
        assert_eq!(
            without_app_name("Mealmark | Pricing", "Mealmark"),
            Some("Pricing".to_string())
        );
        assert_eq!(
            without_app_name("Mealmark: Pricing", "Mealmark"),
            Some("Pricing".to_string())
        );
        assert_eq!(
            without_app_name("Pricing: Mealmark", "Mealmark"),
            Some("Pricing".to_string())
        );
        assert_eq!(without_app_name("Mealmark", "Mealmark"), None);
        assert_eq!(
            without_app_name("Mealmarker Pro", "Mealmark"),
            Some("Mealmarker Pro".to_string())
        );
        assert_eq!(
            without_app_name("Mealmark-Pro", "Mealmark"),
            Some("Mealmark-Pro".to_string())
        );
        assert_eq!(
            without_app_name("Pricing", "Mealmark"),
            Some("Pricing".to_string())
        );
    }

    fn write_mtime(path: &std::path::Path, body: &str, ms: std::time::SystemTime) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(ms)
            .unwrap();
    }

    #[test]
    fn site_inventory_skips_the_book_output_node_modules_and_dot_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let new = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        // the site root is the yaml folder itself, so the book output sits inside it
        write_mtime(&root.join("index.html"), "home", old);
        write_mtime(&root.join("style.css"), "body{}", old);
        write_mtime(&root.join("book/shots/x.jpg"), "jpg", new);
        write_mtime(&root.join("book/design.html"), "<p>book</p>", new);
        write_mtime(&root.join("node_modules/dep/index.js"), "js", new);
        write_mtime(&root.join(".git/objects/pack"), "pack", new);
        write_mtime(&root.join(".hidden/page.html"), "hidden", new);
        let landing: serde_norway::Value = serde_norway::from_str("site: .\n").unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), root);
        assert!(inventory.problems.is_empty(), "{:?}", inventory.problems);
        let page = inventory
            .pages
            .iter()
            .find(|x| x.rel == "index.html")
            .expect("index.html missing");
        let html_ms = file_mtime_ms(&root.join("index.html"));
        assert_eq!(
            page.input_ms,
            html_ms.max(file_mtime_ms(&root.join("style.css"))),
            "book/, node_modules and dot-folders fed the input time"
        );
        assert!(
            !inventory
                .pages
                .iter()
                .any(|x| x.rel.contains("design.html")),
            "the book output became a site page: {:?}",
            inventory.pages.iter().map(|x| &x.rel).collect::<Vec<_>>()
        );
        assert!(!inventory.pages.iter().any(|x| x.rel.starts_with(".hidden")));
        assert!(!inventory
            .pages
            .iter()
            .any(|x| x.rel.starts_with("node_modules")));
    }

    #[test]
    fn site_inventory_names_each_pages_entry_without_a_match() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("blog")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("blog/post.html"), "post").unwrap();
        let landing: serde_norway::Value = serde_norway::from_str(
            "site: site
pages:
  - blog/post.html
  - prcing/*.html
  - 'index.html'
",
        )
        .unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
        assert!(
            inventory
                .problems
                .iter()
                .any(|x| x == "parts.landing.pages: no match: prcing/*.html"),
            "{:?}",
            inventory.problems
        );
        assert_eq!(
            inventory
                .problems
                .iter()
                .filter(|x| x.contains("no match"))
                .count(),
            1,
            "{:?}",
            inventory.problems
        );
        assert!(
            inventory.pages.iter().any(|x| x.rel == "blog/post.html"),
            "matching pages are still captured: {:?}",
            inventory.problems
        );
        let bad: serde_norway::Value = serde_norway::from_str(
            "site: site
pages:
  - blog/post.html
  - '[unclosed'
",
        )
        .unwrap();
        let inventory = site_landing_inventory(bad.as_mapping().unwrap(), tmp.path());
        assert!(
            inventory
                .problems
                .iter()
                .any(|x| x == "parts.landing.pages: invalid pattern: [unclosed"),
            "{:?}",
            inventory.problems
        );
        assert!(inventory.pages.iter().any(|x| x.rel == "blog/post.html"));
    }

    #[test]
    fn landing_site_and_url_are_both_shown_and_the_public_page_is_live() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("site/index.html"),
            "<!doctype html><title>Built page | Demo</title><p>built</p>",
        );
        write(
            &site_shot_path(&root.join("book"), "index.html", 390),
            "jpg",
        );
        write(&root.join("book/shots/landing/pricing-390.jpg"), "jpg");
        write(&root.join("book/shots/landing/pricing-1280.jpg"), "jpg");
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nmarket:\n  locales: [en]\nparts:\n  landing:\n    url: https://example.com/pricing\n    site: site\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("<h3>Built page</h3>"), "site row missing");
        assert!(
            d.contains("<h3>pricing <span class=\"tag\">Live</span></h3>"),
            "live row missing: {d}"
        );
        assert!(d.contains("src=\"./shots/site/index.html-390.jpg\""));
        assert!(d.contains("src=\"./shots/landing/pricing-390.jpg\""));
    }

    #[test]
    fn build_report_carries_the_landing_problems() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("site/index.html"), "<!doctype html><p>x</p>");
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  landing:\n    site: site\n    pages: [prcing/*.html]\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        assert!(
            report
                .problems
                .iter()
                .any(|x| x == "parts.landing.pages: no match: prcing/*.html"),
            "build does not surface the pages problem: {:?}",
            report.problems
        );
        let missing: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  landing:\n    site: nowhere\n")
                .unwrap();
        let report = build_report(&missing, root);
        assert!(
            report
                .problems
                .iter()
                .any(|x| x.contains("parts.landing.site: folder not found")),
            "{:?}",
            report.problems
        );
    }

    #[test]
    fn a_missing_site_capture_shows_the_reason_thumbs_left() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("site/index.html"),
            "<!doctype html><title>Built page | Demo</title><p>built</p>",
        );
        for w in [390, 1280] {
            let shot = site_shot_path(&root.join("book"), "index.html", w);
            write(&capture_error_path(&shot), "page did not finish in 20s");
        }
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nmarket:\n  locales: [en]\nparts:\n  landing:\n    site: site\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(
            d.contains("page did not finish in 20s"),
            "the tile does not say why: {d}"
        );
        assert!(
            !d.contains("not rendered yet: appbook thumbs"),
            "the stale hint stays when a reason exists"
        );
    }

    #[test]
    fn file_names_use_only_declared_locale_spellings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = BuildCache::new();
        let boards = ["at-home", "home-dark", "no-results", "results"];
        let probe = |name: &str, locales: &[String]| {
            let file = root.join("shots").join(format!("{name}.jpg"));
            let spellings = build_locale_spellings(locales);
            let found = capture_probe_detail(&file, &spellings, |full, rest| {
                !boards.contains(&full) && boards.contains(&rest)
            });
            (
                path_language(&ctx, root, &found.probe, locales).locale,
                found.name,
            )
        };
        for (locales, de) in [
            (vec!["en".to_string(), "de".to_string()], "de"),
            (vec!["en".to_string(), "de-DE".to_string()], "de-DE"),
        ] {
            for (name, language, board) in [
                ("paywall-pro-de", Some(de), "paywall-pro"),
                ("log-in-de", Some(de), "log-in"),
                ("no-results", None, "no-results"),
                ("home-de-390", Some(de), "home"),
                ("paywall-de-dark", None, "paywall-de-dark"),
                ("compare-en-de", Some(de), "compare-en"),
                ("de-home-dark", Some(de), "home-dark"),
                ("de-at-home", Some(de), "at-home"),
                ("home-de.html-390", Some(de), "home-de.html"),
            ] {
                let (got_language, got_board) = probe(name, &locales);
                assert_eq!(
                    got_language.as_deref(),
                    language,
                    "{name} language in {locales:?}"
                );
                assert_eq!(got_board, board, "{name} board in {locales:?}");
            }
        }
        let no = vec!["en".to_string(), "no".to_string()];
        let (language, board) = probe("no-results", &no);
        assert!(language.is_none());
        assert_eq!(board, "no-results");
    }

    #[test]
    fn language_folders_above_the_yaml_count_without_crossing_languages() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let root = project.join("product/appbook");
        html_board(&root.join("boards/home.html"));
        write(&project.join("design/de/home-390.jpg"), "de");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: ../../design\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, &root);
        let files = scan_files(&root, Some(&Value::String("../../design".into())), true);
        assert_eq!(files.len(), 1);
        let caps = Captures::new(&ctx, files.clone(), &names);
        assert_eq!(caps.of(&ctx, &root.join("boards/home.html"), 390), None);

        write(&project.join("design/en/home-390.jpg"), "en");
        let files = scan_files(&root, Some(&Value::String("../../design".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        let english = root.join("../../design/en/home-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/home.html"), 390),
            Some(english.as_path())
        );
        assert_eq!(
            logical_key(
                &ctx,
                &root,
                &project.join("design/de/home-390.jpg"),
                &["en".into(), "de".into()]
            ),
            "../../design/home-390"
        );

        write(&project.join("site/en/index-1280.jpg"), "en");
        write(&project.join("site/de/index-1280.jpg"), "de");
        let landing: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  landing:\n    shots: ../../site/*/*.jpg\n",
        )
        .unwrap();
        let d = design_book_with_cache(&landing, &root, &BuildCache::new());
        assert_eq!(d.matches("data-key=\"../../site/index#1280\"").count(), 2);
        assert!(!d.contains("data-key=\"../../site/en/index#1280\""));
        assert!(!d.contains("data-key=\"../../site/de/index#1280\""));
    }

    #[test]
    fn an_exact_now_capture_overlay_wins_over_an_undeclared_loose_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/home-390.jpg"), "exact");
        write(&root.join("now/fr-home-390.jpg"), "loose");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        let start = d.find("<a class=\"cap\" href=\"").expect("an overlay");
        let tag = &d[start..start + 180];
        assert!(tag.contains("/home-390.jpg"), "{tag}");
        assert!(!tag.contains("fr-home-390.jpg"), "{tag}");
        assert!(d.contains("fr-home-390.jpg"));
    }

    #[test]
    fn mixed_suffix_and_folder_boards_are_capture_rivals() {
        let source = "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards\n";

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/a/home-de.html"));
        html_board(&root.join("boards/b/de/home.html"));
        write(&root.join("shots/b/de/home-390.jpg"), "capture");
        let spec: Spec = serde_norway::from_str(source).unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        let capture = root.join("shots/b/de/home-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/b/de/home.html"), 390),
            Some(capture.as_path())
        );
        assert_eq!(
            caps.of(&ctx, &root.join("boards/a/home-de.html"), 390),
            None
        );

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/a/de/home.html"));
        html_board(&root.join("boards/b/home-de.html"));
        write(&root.join("shots/b/home-de-390.jpg"), "capture");
        let spec: Spec = serde_norway::from_str(source).unwrap();
        let ctx = BuildCache::new();
        let names = Names::new(&ctx, &spec, root);
        let files = scan_files(root, Some(&Value::String("shots".into())), true);
        let caps = Captures::new(&ctx, files, &names);
        let capture = root.join("shots/b/home-de-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/b/home-de.html"), 390),
            Some(capture.as_path())
        );
        assert_eq!(
            caps.of(&ctx, &root.join("boards/a/de/home.html"), 390),
            None
        );

        let exact_case = |suffix_board: &str, capture_name: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join(format!("boards/{suffix_board}")));
            html_board(&root.join("boards/de/home.html"));
            write(&root.join(format!("shots/{capture_name}")), "capture");
            let spec: Spec = serde_norway::from_str(source).unwrap();
            let ctx = BuildCache::new();
            let names = Names::new(&ctx, &spec, root);
            let files = scan_files(root, Some(&Value::String("shots".into())), true);
            let caps = Captures::new(&ctx, files, &names);
            let capture = root.join(format!("shots/{capture_name}"));
            assert_eq!(
                caps.of(&ctx, &root.join(format!("boards/{suffix_board}")), 390),
                Some(capture.as_path())
            );
            assert_eq!(caps.of(&ctx, &root.join("boards/de/home.html"), 390), None);
        };
        for capture_name in ["home-de-390.jpg", "home-de.html-390.jpg"] {
            exact_case("app/home-de.html", capture_name);
            exact_case("mobile/app/home-de.html", capture_name);
        }
    }

    #[test]
    fn web_map_now_exact_file_wins_over_its_jpg_form() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/home-390.jpg"), "jpg");
        write(&root.join("now/home-390.png"), "png");
        write(
            &root.join("map.json"),
            r#"[{"now":"home-390.png","target":"boards/home.html","screen":"home","state":"today","width":390}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            "parts:\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("class=\"cap\" href=\"../now/home-390.png\""));
        assert!(!d.contains("../now/home-390.jpg"));
    }

    #[test]
    fn web_map_now_jpg_fallback_is_filtered_by_language_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/de/home.html"));
        write(&root.join("now/en/home-390.png"), "english png");
        write(&root.join("now/de/home-390.jpg"), "german jpg");
        write(
            &root.join("map.json"),
            r#"[{"now":"home-390.png","target":"boards/de/home.html","screen":"home","state":"today","width":390}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("class=\"cap\" href=\"../now/de/home-390.jpg\""));
        assert!(!d.contains("../now/en/home-390.png"));
    }

    #[test]
    fn a_declared_loose_capture_stays_an_extra_tile_in_its_language() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/de-new-home-390.jpg"), "loose");
        write(&root.join("now/en/no-new-home-390.jpg"), "foldered");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de, no]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(!d.contains("class=\"cap\" href=\"../now/de-new-home-390.jpg\""));
        assert!(d.contains(
            "data-l=\"de\" data-k=\"live\" data-kinds=\"live\" data-key=\"boards/home#capture-"
        ));
        assert!(d.contains("../now/de-new-home-390.jpg"));
        assert!(d.contains("Deutsch"));
        assert!(d.contains(
            "data-l=\"en\" data-k=\"live\" data-kinds=\"live\" data-key=\"boards/home#capture-"
        ));
        assert!(!d.contains("data-l=\"no\" data-k=\"live\""));
        assert!(d.contains("../now/en/no-new-home-390.jpg"));
    }

    #[test]
    fn a_capture_named_like_a_board_keeps_the_default_language() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/no-results.html"));
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/no-results-390.jpg"), "exact");
        write(&root.join("now/no-cards-390.jpg"), "named");
        write(
            &root.join("map.json"),
            r#"[{"now":"no-results-390.jpg","target":"boards/no-results.html","screen":"home","state":"exact","width":390},{"now":"no-cards-390.jpg","target":"boards/home.html","screen":"home","state":"named","width":390}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, no]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/no-results-390.jpg\"")
                .count(),
            2
        );
        assert!(d.contains("class=\"cap\" href=\"../now/no-cards-390.jpg\""));
        assert!(!d.contains("data-key=\"boards/no-results#capture-"));
    }

    #[test]
    fn a_web_map_now_file_stays_on_its_named_target_beside_prefixed_boards() {
        for (target, unrelated, capture) in [
            ("search.html", "search-results.html", "no-results-390.jpg"),
            ("home.html", "flash-cards.html", "no-cards-390.jpg"),
            ("home.html", "cards.html", "no-cards-390.jpg"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join("boards").join(target));
            html_board(&root.join("boards").join(unrelated));
            write(&root.join("now").join(capture), "capture");
            write(
                &root.join("map.json"),
                &format!(
                    r#"[{{"now":"{capture}","target":"boards/{target}","screen":"home","state":"exact","width":390}}]"#
                ),
            );
            let spec: Spec = serde_norway::from_str(
                "market:\n  locales: [en, no]\nparts:\n  mobile:\n    sections:\n      - section: Boards\n        boards: boards\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
            )
            .unwrap();
            let d = design_book_with_cache(&spec, root, &BuildCache::new());
            let overlay = format!("class=\"cap\" href=\"../now/{capture}\"");
            assert_eq!(
                d.matches(overlay.as_str()).count(),
                1,
                "{capture} did not overlay boards/{target}"
            );
        }
    }

    #[test]
    fn web_map_named_file_uses_the_default_locale_not_the_longest_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/no-cards-390.jpg"), "capture");
        write(
            &root.join("map.json"),
            r#"[{"now":"no-cards-390.jpg","target":"boards/home.html","screen":"home","state":"home","width":390}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de-DE]\nparts:\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/no-cards-390.jpg\"")
                .count(),
            1
        );
    }

    #[test]
    fn web_map_named_files_keep_their_target_language_beside_the_default_row() {
        for (german_target, english_target, capture) in [
            ("de/01-home.html", "01-home.html", "de-home-390.jpg"),
            ("01-home-de.html", "01-home.html", "de-home-390.jpg"),
            ("de/home.html", "home.html", "de-new-home-390.jpg"),
            ("de/01-home.html", "01-home.html", "de-app-home-390.jpg"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join("boards").join(german_target));
            html_board(&root.join("boards").join(english_target));
            write(&root.join("now").join(capture), "capture");
            write(
                &root.join("map.json"),
                &format!(
                    r#"[{{"now":"{capture}","target":"boards/{english_target}","screen":"home","state":"english","width":390}},{{"now":"{capture}","target":"boards/{german_target}","screen":"home","state":"german","width":390}}]"#
                ),
            );
            let spec: Spec = serde_norway::from_str(
                "market:\n  locales: [en, de]\nparts:\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
            )
            .unwrap();
            let d = design_book_with_cache(&spec, root, &BuildCache::new());
            let overlay = format!("class=\"cap\" href=\"../now/{capture}\"");
            assert_eq!(
                d.matches(overlay.as_str()).count(),
                2,
                "{capture} did not overlay both boards for {german_target}"
            );
        }
    }

    #[test]
    fn a_named_web_map_file_keeps_its_own_language_when_the_target_fit_is_loose() {
        for (target, capture) in [
            ("search-results.html", "no-results-390.jpg"),
            ("search.html", "no-results-search-390.jpg"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join("boards").join(target));
            write(&root.join("now").join(capture), "capture");
            write(
                &root.join("map.json"),
                &format!(
                    r#"[{{"now":"{capture}","target":"boards/{target}","screen":"home","state":"exact","width":390}}]"#
                ),
            );
            let spec: Spec = serde_norway::from_str(
                "market:\n  locales: [en, no]\nparts:\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
            )
            .unwrap();
            let d = design_book_with_cache(&spec, root, &BuildCache::new());
            let overlay = format!("class=\"cap\" href=\"../now/{capture}\"");
            assert_eq!(
                d.matches(overlay.as_str()).count(),
                1,
                "{capture} did not overlay boards/{target}"
            );
        }
    }

    #[test]
    fn a_prefixed_shot_belongs_to_the_exact_language_variant_not_an_unrelated_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        html_board(&root.join("boards/de/home.html"));
        html_board(&root.join("boards/switch-de-home.html"));
        write(&root.join("shots/de-home-390.jpg"), "capture");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            board_image(&d, "boards/de/home.html"),
            "../shots/de-home-390.jpg"
        );
        assert_ne!(
            board_image(&d, "boards/switch-de-home.html"),
            "../shots/de-home-390.jpg"
        );
    }

    #[test]
    fn a_prefixed_now_capture_keeps_its_overlay_beside_an_unrelated_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        html_board(&root.join("boards/de/home.html"));
        html_board(&root.join("boards/switch-de-home.html"));
        write(&root.join("now/home-390.jpg"), "english");
        write(&root.join("now/de-home-390.jpg"), "german");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(board_tile(&d, "boards/de/home.html")
            .contains("class=\"cap\" href=\"../now/de-home-390.jpg\""));
        assert!(board_tile(&d, "boards/switch-de-home.html")
            .contains("class=\"cap\" href=\"../now/de-home-390.jpg\""));
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/de-home-390.jpg\"")
                .count(),
            2
        );
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/home-390.jpg\"")
                .count(),
            1
        );
    }

    #[test]
    fn a_prefixed_now_capture_for_a_tail_board_without_its_language_is_a_language_extra() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/app-home.html"));
        write(&root.join("now/de-home-390.jpg"), "german");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(!d.contains("class=\"cap\" href=\"../now/de-home-390.jpg\""));
        assert!(d.contains("data-l=\"de\" data-k=\"live\""));
        assert!(d.contains("../now/de-home-390.jpg"));
    }

    #[test]
    fn numbered_boards_keep_tail_captures_in_the_default_language() {
        let case = |locales: &str, board: &str, capture: &str, language: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            html_board(&root.join(format!("boards/{board}")));
            write(&root.join(format!("now/{capture}")), "capture");
            let spec: Spec = serde_norway::from_str(&format!(
                "market:\n  locales: [{locales}]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n"
            ))
            .unwrap();
            let d = design_book_with_cache(&spec, root, &BuildCache::new());
            let overlay = format!("class=\"cap\" href=\"../now/{capture}\"");
            assert!(d.contains(overlay.as_str()), "{overlay}");
            let foreign = format!("data-l=\"{language}\" data-k=\"live\"");
            assert!(!d.contains(foreign.as_str()), "{foreign}");
        };
        case("en, no", "01-no-results.html", "no-results-390.jpg", "no");
        case("en, de", "01-de-escalate.html", "de-escalate-390.jpg", "de");
    }

    #[test]
    fn a_numbered_tail_wins_over_a_legacy_prefix_when_the_rest_is_also_a_board() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/01-no-results.html"));
        html_board(&root.join("boards/results.html"));
        write(&root.join("now/no-results-390.jpg"), "capture");
        write(
            &root.join("map.json"),
            r#"[{"now":"no-results-390.jpg","target":"boards/01-no-results.html","screen":"home","state":"exact","width":390}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, no]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n  web:\n    map: map.json\n    base: .\n    now: now\n    sections:\n      - section: Home\n        screens: [home]\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/no-results-390.jpg\"")
                .count(),
            2
        );
    }

    #[test]
    fn numbered_language_variants_take_their_own_legacy_prefixed_captures() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/01-home.html"));
        html_board(&root.join("boards/de/01-home.html"));
        write(&root.join("now/home-390.jpg"), "english");
        write(&root.join("now/de-home-390.jpg"), "german");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/home-390.jpg\"")
                .count(),
            1
        );
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/de-home-390.jpg\"")
                .count(),
            1
        );
    }

    #[test]
    fn a_now_capture_overlays_every_rendered_board_it_fits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        html_board(&root.join("boards/01-home.html"));
        write(&root.join("now/home-390.jpg"), "capture");
        let spec: Spec = serde_norway::from_str(
            "parts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(
            d.matches("class=\"cap\" href=\"../now/home-390.jpg\"")
                .count(),
            2
        );
    }

    #[test]
    fn a_legacy_prefixed_capture_without_its_language_variant_stays_a_language_extra() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/01-home.html"));
        write(&root.join("now/de-home-390.jpg"), "german");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(!d.contains("class=\"cap\" href=\"../now/de-home-390.jpg\""));
        assert!(d.contains("data-l=\"de\" data-k=\"live\""));
        assert!(d.contains("../now/de-home-390.jpg"));
    }

    #[test]
    fn a_loose_capture_prefix_normalises_underscores_before_its_language_guess() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("now/de_new-home-390.jpg"), "loose");
        let spec: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    now: now\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(!d.contains("class=\"cap\" href=\"../now/de_new-home-390.jpg\""));
        assert!(d.contains("data-l=\"de\" data-k=\"live\""));
        assert!(d.contains("../now/de_new-home-390.jpg"));
    }

    #[test]
    fn exact_capture_names_and_extensions_rank_before_rebuilt_spellings() {
        let build_caps = |root: &Path, source: &str| {
            let spec: Spec = serde_norway::from_str(source).unwrap();
            let ctx = BuildCache::new();
            let names = Names::new(&ctx, &spec, root);
            let files = scan_files(root, Some(&Value::String("shots".into())), true);
            let caps = Captures::new(&ctx, files, &names);
            (ctx, caps)
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        write(&root.join("shots/home-390.png"), "png");
        write(&root.join("shots/home-390.webp"), "webp");
        write(&root.join("shots/home-390.jpg"), "jpg");
        let (ctx, caps) = build_caps(
            root,
            "parts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        );
        let jpg = root.join("shots/home-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/home.html"), 390),
            Some(jpg.as_path())
        );

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        html_board(&root.join("boards/home-de.html"));
        write(&root.join("shots/de-home-390.jpg"), "legacy");
        write(&root.join("shots/home-de-390.jpg"), "exact");
        let (ctx, caps) = build_caps(
            root,
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        );
        let exact = root.join("shots/home-de-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/home-de.html"), 390),
            Some(exact.as_path())
        );

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/home.html"));
        html_board(&root.join("boards/home-de.html"));
        write(&root.join("shots/de/home-390.jpg"), "logical");
        write(&root.join("shots/de/home-de-390.jpg"), "exact");
        let (ctx, caps) = build_caps(
            root,
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        );
        let exact = root.join("shots/de/home-de-390.jpg");
        assert_eq!(
            caps.of(&ctx, &root.join("boards/home-de.html"), 390),
            Some(exact.as_path())
        );

        write(&root.join("shots/a/plain-390.jpg"), "a");
        write(&root.join("shots/b/plain-390.jpg"), "b");
        html_board(&root.join("boards/plain.html"));
        let (ctx, caps) = build_caps(
            root,
            "market:\n  locales: [en, de]\nparts:\n  mobile:\n    shots: shots\n    sections:\n      - section: Main\n        boards: boards/*.html\n",
        );
        assert_eq!(caps.of(&ctx, &root.join("boards/plain.html"), 390), None);
    }

    #[test]
    fn steps_flows_and_web_map_use_the_same_language_folder_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        html_board(&root.join("boards/en/flow.html"));
        html_board(&root.join("boards/de/flow.html"));
        html_board(&root.join("boards/en/step.html"));
        html_board(&root.join("boards/de/step.html"));
        write(
            &root.join("web-map.json"),
            r#"[{"now":null,"target":"boards/en/flow.html","screen":"home","state":"Home"},{"now":null,"target":"boards/de/flow.html","screen":"home","state":"Home"}]"#,
        );
        let spec: Spec = serde_norway::from_str(
            r#"
market:
  locales: [en, de]
parts:
  mobile:
    sections:
      - section: Main
        steps:
          - title: Flow
            boards: boards/*/step.html
    flows:
      - section: Main
        title: Flow row
        boards: [boards/en/flow.html, boards/de/flow.html]
  web:
    map: web-map.json
    base: .
    sections:
      - section: Home
        screens: [home]
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(d.matches("data-key=\"boards/flow\"").count(), 2);
        assert_eq!(d.matches("data-key=\"boards/step\"").count(), 2);
        assert!(d.matches("data-key=\"boards/flow#").count() >= 2);
        assert!(d.contains("data-l=\"en\" data-k=\"board\""));
        assert!(d.contains("data-l=\"de\" data-k=\"board\""));
    }

    #[test]
    fn store_frame_size_groups_keep_order_split_compare_and_unknown_goes_last() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("frames/en/01-wide.png"), 100, 200);
        png_file(&root.join("frames/en/02-narrow.png"), 90, 200);
        png_file(&root.join("frames/en/03-wide.png"), 100, 200);
        write(&root.join("frames/en/04-unreadable.jpg"), "not a jpeg");
        let spec: Spec = serde_norway::from_str(
            r#"
app:
  name: Demo
market:
  countries: [US]
  locales: [en]
parts:
  store:
    frames: frames/{locale}/*
competitors:
  - name: Rival
    app_store_id: ''
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        let at = |x: &str| d.find(x).unwrap_or_else(|| panic!("missing {x}"));
        let wide_head = at("Phone frames · 100×200");
        let first = at("01-wide.png");
        let second_wide = at("03-wide.png");
        let narrow_head = at("Phone frames · 90×200");
        let narrow = at("02-narrow.png");
        let unread = at("04-unreadable.jpg");
        assert!(
            wide_head < first && first < second_wide,
            "first size keeps its files in list order"
        );
        assert!(
            second_wide < narrow_head && narrow_head < narrow,
            "groups follow their first file"
        );
        assert!(narrow < unread, "unreadable files form the last group");
        assert_eq!(d.matches("Phone frames · 100×200").count(), 1);
        assert_eq!(d.matches("Phone frames · 90×200").count(), 1);
        assert!(
            d.contains("<h4 class=\"sub\">Phone frames</h4>"),
            "the unreadable group has no size"
        );
        let wide_btn = at("data-cmp=\"store-en-100x200\"");
        let narrow_btn = at("data-cmp=\"store-en-90x200\"");
        let unread_btn = at("data-cmp=\"store-en-unknown-size\"");
        assert!(
            wide_head < wide_btn && wide_btn < first,
            "the first size's compare button stands with its group"
        );
        assert!(
            narrow_head < narrow_btn && narrow_btn < narrow,
            "the second size's compare button stands with its group"
        );
        assert!(
            unread_btn > narrow && unread_btn < unread,
            "the unreadable group's compare button stands with its group"
        );
        assert!(!d.contains("data-cmp=\"store-en\""));

        let marker = "<script type=\"application/json\" id=\"cmp-data\">";
        let start = d.find(marker).expect("missing cmp-data") + marker.len();
        let end = d[start..].find("</script>").expect("unterminated cmp-data");
        let v: serde_json::Value = serde_json::from_str(&d[start..start + end]).unwrap();
        let sets = v["sets"].as_array().unwrap();
        let find_set = |id: &str| {
            sets.iter()
                .find(|x| x["id"].as_str() == Some(id))
                .unwrap_or_else(|| panic!("missing panel set {id}: {sets:?}"))
        };
        assert_eq!(
            find_set("store-en-100x200")["label"],
            serde_json::json!("Store · English · 100×200")
        );
        assert_eq!(
            find_set("store-en-100x200")["alias"],
            serde_json::json!("store-en")
        );
        assert!(find_set("store-en-90x200")["alias"].is_null());
        assert_eq!(
            find_set("store-en-90x200")["label"],
            serde_json::json!("Store · English · 90×200")
        );
        assert_eq!(
            find_set("store-en-unknown-size")["label"],
            serde_json::json!("Store · English")
        );
        assert_eq!(
            find_set("store-en-100x200")["frames"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(store_grid_class(7, false), "asf asf7");
        assert_eq!(store_grid_class(8, false), "asf asf8");
        assert_eq!(store_grid_class(9, false), "asf asf8");
        assert_eq!(store_grid_class(2, false), "asf");
        assert_eq!(store_grid_class(2, true), "asw");
    }

    #[test]
    fn flat_store_globs_scan_subfolders_only_for_phone_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("frames/shared.jpg"), "f");
        write(&root.join("frames/de/nested.jpg"), "f");
        write(&root.join("large/shared.jpg"), "l");
        write(&root.join("large/de/german.jpg"), "l");
        write(&root.join("play/shared.jpg"), "p");
        write(&root.join("play/de/german.jpg"), "p");
        let spec: Spec = serde_norway::from_str(
            r#"
market:
  locales: [en, de]
parts:
  store:
    frames: frames/*.jpg
    large: large/*.jpg
    play: play/*.jpg
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("frames/de/nested.jpg"));
        assert!(d.contains("large/shared.jpg"));
        assert!(d.contains("play/shared.jpg"));
        assert!(!d.contains("large/de/german.jpg"));
        assert!(!d.contains("play/de/german.jpg"));
    }

    #[test]
    fn configured_store_kinds_with_no_files_say_so_once_in_each_language() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            r#"
market:
  locales: [en, de]
parts:
  store:
    frames: frames/{locale}/*.jpg
    large: large/{locale}/*.jpg
    play: play/{locale}/*.jpg
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert_eq!(d.matches("No store frames yet.").count(), 2);
        assert_eq!(d.matches("No large store frames yet.").count(), 2);
        assert_eq!(d.matches("No Google Play assets yet.").count(), 2);

        let frames_only: Spec = serde_norway::from_str(
            r#"
market:
  locales: [en, de]
parts:
  store:
    frames: frames/{locale}/*.jpg
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&frames_only, root, &BuildCache::new());
        assert_eq!(d.matches("No store frames yet.").count(), 2);
        assert!(!d.contains("Large phone frames"));
        assert!(!d.contains("Google Play"));

        let disabled: Spec = serde_norway::from_str(
            "market:\n  locales: [en, de]\nparts:\n  store:\n    frames: frames/{locale}/*.jpg\n    large: []\n    play: false\n",
        )
        .unwrap();
        let d = design_book_with_cache(&disabled, root, &BuildCache::new());
        assert_eq!(d.matches("No store frames yet.").count(), 2);
        assert!(!d.contains("Large phone frames"));
        assert!(!d.contains("Google Play"));
        assert!(!store_kind_configured(Some(&Value::Null)));
    }

    #[test]
    fn store_language_blocks_group_kinds_copy_shared_files_and_note_only_missing_languages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("frames/en/01.jpg"), "f");
        write(&root.join("frames/de/01.jpg"), "f");
        write(&root.join("large/en/01.jpg"), "l");
        write(&root.join("play/en/icon.png"), "p");
        write(&root.join("play/de/icon.png"), "p");
        write(&root.join("play/shared.jpg"), "s");
        let spec: Spec = serde_norway::from_str(
            r#"
market:
  locales: [en, de]
parts:
  store:
    frames: frames/{locale}/*.jpg
    large: large/{locale}/*.jpg
    play: ["play/{locale}/icon.png", play/shared.jpg]
"#,
        )
        .unwrap();
        let d = design_book_with_cache(&spec, root, &BuildCache::new());
        assert!(d.contains("<h4 class=\"sub\">Phone frames</h4>"));
        assert!(d.contains("<h4 class=\"sub\">Large phone frames</h4>"));
        assert!(d.contains("<h4 class=\"sub\">Large phone frames</h4><div class=\"asf\">"));
        assert!(d.contains("<h4 class=\"sub\">Google Play</h4>"));
        assert!(d.contains("No large phone frames in this language."));
        assert!(!d.contains("No phone frames in this language."));
        assert_eq!(d.matches("data-shared=\"frames:").count(), 0);
        assert!(d.matches("play/shared.jpg").count() >= 2);
        assert!(d.contains("data-shared=\"play:"));
        assert!(d.contains("<bdi>English</bdi>"));
        assert!(d.contains("<bdi>Deutsch</bdi>"));

        let large_only: Spec = serde_norway::from_str(
            "market:
  locales: [en]
parts:
  store:
    large: large/{locale}/*.jpg
",
        )
        .unwrap();
        let d = design_book_with_cache(&large_only, root, &BuildCache::new());
        assert!(d.contains("<h4 class=\"sub\">Large phone frames</h4>"));
    }

    #[test]
    fn locale_labels_are_native_regional_unknown_or_rtl_safe() {
        let declared = vec![
            "en-US".to_string(),
            "en-GB".to_string(),
            "ar-SA".to_string(),
            "xx-YY".to_string(),
        ];
        assert_eq!(locale_label("en-US", &declared), "English (US)");
        assert_eq!(locale_label("en-GB", &declared), "English (UK)");
        let bare_and_region = vec!["en".to_string(), "en-GB".to_string()];
        assert_eq!(locale_label("en", &bare_and_region), "English");
        assert_eq!(locale_label("en-GB", &bare_and_region), "English (UK)");
        assert_eq!(locale_label("ar-SA", &declared), "العربية");
        assert_eq!(locale_label("xx-YY", &declared), "XX-YY");
        assert_eq!(locale_label("zh-Hans", &declared), "简体中文");
        let norsk = vec!["nb".to_string(), "nn".to_string()];
        assert_eq!(
            (locale_label("nb", &norsk), locale_label("nn", &norsk)),
            ("Norsk (NB)".to_string(), "Norsk (NN)".to_string())
        );
    }

    #[test]
    fn build_cache_does_not_repeat_folder_or_file_work() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Populate 1 own app + 5 competitors across 2 countries with meta.json, reviews.json, and captures
        let countries = ["us", "de"];
        let competitors = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"];
        for cc in countries {
            write(
                &root.join(format!("store/demo/{cc}/meta.json")),
                r#"{"id":"100001","name":"Demo","seller":"Demo Inc","icon":"icon.jpg","price":"Free","rating":4.8,"ratings":500,"genre":"Utilities","screenshots":["01.jpg","02.jpg"]}"#,
            );
            write(&root.join(format!("store/demo/{cc}/icon.jpg")), "ic");
            write(&root.join(format!("store/demo/{cc}/01.jpg")), "s1");
            write(&root.join(format!("store/demo/{cc}/02.jpg")), "s2");
            write(&root.join(format!("store/demo/{cc}/reviews.json")), "[]");
            for (i, comp) in competitors.iter().enumerate() {
                let sl = slug(comp);
                write(
                    &root.join(format!("store/{sl}/{cc}/meta.json")),
                    &format!(
                        r#"{{"id":"{}","name":"{comp}","seller":"{comp} Co","icon":"icon.jpg","price":"Free","rating":4.5,"ratings":{},"genre":"Utilities","screenshots":["01.jpg","02.jpg"]}}"#,
                        200000 + i,
                        100 + i * 50
                    ),
                );
                write(&root.join(format!("store/{sl}/{cc}/icon.jpg")), "ic");
                write(&root.join(format!("store/{sl}/{cc}/01.jpg")), "s1");
                write(&root.join(format!("store/{sl}/{cc}/02.jpg")), "s2");
                write(&root.join(format!("store/{sl}/{cc}/reviews.json")), "[]");
                write(&root.join(format!("captures/{sl}/01.jpg")), "c1");
            }
        }

        // Creative sets & store frames
        for set in ["set-a", "set-b", "set-c"] {
            write(&root.join(format!("sets/{set}/01.jpg")), "f1");
            write(&root.join(format!("sets/{set}/02.jpg")), "f2");
        }

        // 4 mobile sections sharing one shots folder and one now folder
        let sections = ["sec1", "sec2", "sec3", "sec4"];
        let add_boards = |range: std::ops::Range<usize>| {
            for sec in &sections {
                for i in range.clone() {
                    write(
                        &root.join(format!("boards/{sec}/screen-{i:02}.html")),
                        &format!(
                            "<!doctype html><html><head><title>Screen {sec} {i} | Demo</title><meta name=\"description\" content=\"Desc {sec} {i}\"></head><body></body></html>"
                        ),
                    );
                    write(
                        &root.join(format!("boards/{sec}/screen-{i:02}-de.html")),
                        &format!(
                            "<!doctype html><html><head><title>Bild {sec} {i}</title></head><body></body></html>"
                        ),
                    );
                    write(
                        &root.join(format!("shots/{sec}/screen-{i:02}-390.jpg")),
                        "shot",
                    );
                    write(
                        &root.join(format!("shots/{sec}/screen-{i:02}-de-390.jpg")),
                        "shot",
                    );
                }
            }
        };
        add_boards(0..2);

        let yaml = r#"
app:
  name: Demo
  app_store_id: "100001"
  store:
    sets:
      - name: Set A
        frames: sets/set-a/*.jpg
      - name: Set B
        frames: sets/set-b/*.jpg
      - name: Set C
        frames: sets/set-c/*.jpg
market:
  countries: [US, DE]
  locales: [en, de]
competitors:
  - name: Alpha
    app_store_id: "200000"
    captures: { store: captures/alpha }
  - name: Beta
    app_store_id: "200001"
    captures: { store: captures/beta }
  - name: Gamma
    app_store_id: "200002"
    captures: { store: captures/gamma }
  - name: Delta
    app_store_id: "200003"
    captures: { store: captures/delta }
  - name: Epsilon
    app_store_id: "200004"
    captures: { store: captures/epsilon }
parts:
  mobile:
    shots: shots
    sections:
      - section: Sec 1
        boards: boards/sec1/*.html
      - section: Sec 2
        boards: boards/sec2/*.html
      - section: Sec 3
        boards: boards/sec3/*.html
      - section: Sec 4
        boards: boards/sec4/*.html
  reference: {}
"#;
        let spec: Spec = serde_norway::from_str(yaml).unwrap();

        let ctx_small = BuildCache::new();
        let html_small = design_book_with_cache(&spec, root, &ctx_small);
        assert!(html_small.contains("Screen sec1 0"));
        let stats_small = ctx_small.stats.borrow().clone();

        // Each (app/competitor, country) meta.json and reviews.json is read at most once
        let max_pairs = (1 + competitors.len()) * countries.len();
        assert_eq!(
            stats_small.meta_reads, max_pairs,
            "expected each meta.json read once, got {stats_small:?}"
        );
        assert_eq!(
            stats_small.reviews_reads, max_pairs,
            "expected each reviews.json read once, got {stats_small:?}"
        );
        assert_eq!(stats_small.canonicalized_symlinks, 0);
        assert_eq!(stats_small.board_reads, sections.len() * 2);

        // Now add 10x more boards, shots, and competitor captures into the SAME folders.
        add_boards(2..22);
        for comp in &competitors {
            let sl = slug(comp);
            for i in 2..12 {
                write(&root.join(format!("captures/{sl}/{i:02}.jpg")), "cap");
            }
        }

        let ctx_large = BuildCache::new();
        let html_large = design_book_with_cache(&spec, root, &ctx_large);
        assert!(html_large.contains("Screen sec4 21"));
        let stats_large = ctx_large.stats.borrow().clone();

        // Adding hundreds of files to existing folders must resolve ZERO extra folders,
        // read ZERO extra directories, canonicalize ZERO extra files, and keep
        // meta/reviews reads unchanged.
        assert_eq!(
            stats_large.canonicalized_dirs, stats_small.canonicalized_dirs,
            "folder resolution grew with file count: small={stats_small:?} large={stats_large:?}"
        );
        assert_eq!(
            stats_large.canonicalized_files, stats_small.canonicalized_files,
            "file canonicalization grew with file count: small={stats_small:?} large={stats_large:?}"
        );
        assert_eq!(
            stats_large.dir_reads, stats_small.dir_reads,
            "directory listings grew with file count: small={stats_small:?} large={stats_large:?}"
        );
        assert_eq!(stats_large.canonicalized_symlinks, 0);
        assert_eq!(stats_large.meta_reads, stats_small.meta_reads);
        assert_eq!(stats_large.reviews_reads, stats_small.reviews_reads);
        assert_eq!(stats_large.board_reads, sections.len() * 22);
    }

    #[test]
    fn build_cache_relative_path_matches_public_for_regular_missing_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let from = root.join("book");
        fs::create_dir_all(&from).unwrap();

        let regular = root.join("assets/a.jpg");
        let regular2 = root.join("assets/b.jpg");
        write(&regular, "a");
        write(&regular2, "b");
        write(&root.join("globbed/c.jpg"), "c");
        write(&root.join("typed/sub/icon.png"), "ic");

        let missing_in_existing = root.join("assets/missing.jpg");
        let missing_nested = root.join("no-such/deep/file.jpg");

        let ctx = BuildCache::new();

        // 1. Folder-listed files skip file canonicalization and symlink checks
        let listed = ctx.tree(&root.join("assets"), true);
        assert_eq!(listed.len(), 2);
        for p in listed.iter() {
            assert_eq!(ctx.relative_path(&from, p), relative_path(&from, p));
        }
        assert_eq!(ctx.stats.borrow().canonicalized_files, 0);
        assert_eq!(ctx.stats.borrow().canonicalized_symlinks, 0);
        assert_eq!(ctx.stats.borrow().symlink_checks, 0);

        // 2. Glob whose last part has a wildcard skips full file canonicalization for regular files
        let globbed = ctx.scan_files(root, Some(&Value::String("globbed/*.jpg".into())), true);
        assert_eq!(globbed.len(), 1);
        assert_eq!(
            ctx.relative_path(&from, &globbed[0]),
            relative_path(&from, &globbed[0])
        );
        assert_eq!(ctx.stats.borrow().canonicalized_files, 0);
        assert_eq!(ctx.stats.borrow().canonicalized_symlinks, 0);
        assert_eq!(ctx.stats.borrow().symlink_checks, 1);

        // 3. Glob whose last part has NO wildcard (literal filename) canonicalizes once in full
        let literal_glob =
            ctx.scan_files(root, Some(&Value::String("typed/*/icon.png".into())), true);
        assert_eq!(literal_glob.len(), 1);
        assert_eq!(
            ctx.relative_path(&from, &literal_glob[0]),
            relative_path(&from, &literal_glob[0])
        );
        assert_eq!(ctx.stats.borrow().canonicalized_files, 1);
        // Second call hits path_cache and does not canonicalize again
        let _ = ctx.relative_path(&from, &literal_glob[0]);
        assert_eq!(ctx.stats.borrow().canonicalized_files, 1);

        // 4. Missing paths match public relative_path
        for p in [&missing_in_existing, &missing_nested] {
            assert_eq!(ctx.relative_path(&from, p), relative_path(&from, p));
        }

        #[cfg(unix)]
        {
            let target_file = root.join("real/pic.jpg");
            write(&target_file, "pic");
            let file_link = root.join("globbed/link.jpg");
            std::os::unix::fs::symlink(&target_file, &file_link).unwrap();

            let target_dir = root.join("real-dir");
            write(&target_dir.join("inside.jpg"), "in");
            let dir_link = root.join("dir-link");
            std::os::unix::fs::symlink(&target_dir, &dir_link).unwrap();

            let dangling = root.join("globbed/dangling.jpg");
            std::os::unix::fs::symlink(root.join("does-not-exist"), &dangling).unwrap();

            // Fresh cache so wildcard glob sees the new symlinks
            let sym_ctx = BuildCache::new();
            let sym_glob =
                sym_ctx.scan_files(root, Some(&Value::String("globbed/*.jpg".into())), true);
            assert!(sym_glob.contains(&file_link));
            for p in [&file_link, &dir_link.join("inside.jpg"), &dangling] {
                assert_eq!(sym_ctx.relative_path(&from, p), relative_path(&from, p));
            }
            assert!(sym_ctx.stats.borrow().canonicalized_symlinks >= 1);

            // Trailing slash on a file or file symlink must not alias the non-slashed spelling
            let slashed_link = PathBuf::from(format!("{}/", file_link.display()));
            assert_eq!(
                sym_ctx.relative_path(&from, &slashed_link),
                relative_path(&from, &slashed_link)
            );
            assert_eq!(
                sym_ctx.relative_path(&from, &file_link),
                relative_path(&from, &file_link)
            );
            let slashed_file = PathBuf::from(format!("{}/", regular.display()));
            assert_eq!(sym_ctx.is_file(&regular), regular.is_file());
            assert_eq!(sym_ctx.is_file(&slashed_file), slashed_file.is_file());
            assert!(!sym_ctx.is_file(&slashed_file));
            assert!(sym_ctx.is_file(&regular));
        }
    }

    #[test]
    fn glob_trailing_slash_does_not_poison_file_glob_in_either_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("boards/home.html"),
            "<!doctype html><html><head><title>Home</title></head><body></body></html>",
        );
        write(
            &root.join("boards/list.html"),
            "<!doctype html><html><head><title>List</title></head><body></body></html>",
        );

        let slash_first = r#"
app:
  name: Demo
market:
  locales: [en]
parts:
  mobile:
    sections:
      - section: One
        boards: "boards/*/"
      - section: Two
        boards: "boards/*"
"#;
        let files_first = r#"
app:
  name: Demo
market:
  locales: [en]
parts:
  mobile:
    sections:
      - section: Two
        boards: "boards/*"
      - section: One
        boards: "boards/*/"
"#;
        for yaml in [slash_first, files_first] {
            let spec: Spec = serde_norway::from_str(yaml).unwrap();
            let cached = design_book_with_cache(&spec, root, &BuildCache::new());
            let uncached = design_book_with_cache(&spec, root, &BuildCache::uncached());
            assert_eq!(cached, uncached);
            assert!(cached.contains("boards/home.html"));
            assert!(cached.contains("boards/list.html"));
        }
    }

    #[test]
    fn dot_slash_landing_shots_do_not_change_store_data_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("frames/en/01.jpg"), "f1");
        write(&root.join("frames/en/02.jpg"), "f2");

        let spec: Spec = serde_norway::from_str(
            r#"
app:
  name: Demo
market:
  locales: [en]
parts:
  landing:
    shots: "./frames/en"
  store:
    frames: "frames/{locale}"
"#,
        )
        .unwrap();

        let cached = design_book_with_cache(&spec, root, &BuildCache::new());
        let uncached = design_book_with_cache(&spec, root, &BuildCache::uncached());
        assert_eq!(cached, uncached);
        assert!(
            cached.contains("data-key=\"store-en/01.jpg\""),
            "expected store-en/01.jpg data-key in Store pane"
        );
    }

    #[test]
    fn cached_build_matches_uncached_across_path_spellings_in_both_orders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Populate every part's files
        write(&root.join("assets/icon.png"), "ic");
        write(&root.join("assets/logo.png"), "lg");
        write(&root.join("landing/home-1280.jpg"), "l1");
        write(&root.join("landing/home-390.jpg"), "l2");
        write(&root.join("frames/en/01.jpg"), "s1");
        write(&root.join("frames/en/02.jpg"), "s2");
        write(&root.join("play/feature.jpg"), "p1");
        write(
            &root.join("boards/sub/home.html"),
            "<!doctype html><html><head><title>Home | Demo</title><meta name=\"description\" content=\"Main screen\"></head><body></body></html>",
        );
        write(
            &root.join("boards/sub/list.html"),
            "<!doctype html><html><head><title>List | Demo</title></head><body></body></html>",
        );
        write(&root.join("shots/sub/home-390.jpg"), "sh1");
        write(&root.join("shots/sub/list-390.jpg"), "sh2");
        write(&root.join("now/en-home-390.jpg"), "n1");
        write(&root.join("desktop/hero.png"), "d1");
        write(
            &root.join("web/target.html"),
            "<!doctype html><html><head><title>Web Target</title></head><body></body></html>",
        );
        write(&root.join("web/now-1280.jpg"), "wn1");
        write(&root.join("web/shots/target-1280.jpg"), "ws1");
        write(
            &root.join("web/map.json"),
            r#"[{"screen":"main","state":"Home","now":"now-1280.jpg","target":"target.html"}]"#,
        );
        write(&root.join("caps/rival/store/01.jpg"), "cs1");
        write(&root.join("caps/rival/landing/home-1280.jpg"), "cl1");
        write(&root.join("caps/rival/onboarding/01.jpg"), "co1");
        write(&root.join("caps/rival/beside/home.jpg"), "cb1");
        write(
            &root.join("store/rival/us/meta.json"),
            r#"{"id":"111111","name":"Rival","seller":"Rival Co","price":"Free","rating":4.6,"ratings":120,"screenshots":["01.jpg"]}"#,
        );
        write(&root.join("store/rival/us/01.jpg"), "st1");
        write(&root.join("store/rival/us/reviews.json"), "[]");
        write(&root.join("docs/spec.html"), "<html></html>");

        let build_yaml = |swap: bool| {
            // Every path family is spelled two ways across ./x, x/, x//y, and a/../a,
            // and `swap` flips which spelling appears first in the YAML.
            let pick = |x: &'static str, y: &'static str| if swap { (y, x) } else { (x, y) };
            let (icon_a, icon_b) = pick("./assets/icon.png", "assets/../assets/icon.png");
            let (logo_a, logo_b) = pick("./assets/logo.png", "assets//logo.png");
            let (doc_a, doc_b) = pick("./docs/spec.html", "docs/../docs/spec.html");
            let (frames_a, frames_b) = pick("./frames/en", "frames//en/");
            let (store_frames_a, _) = pick("frames/{locale}", "frames/{locale}/");
            let (land_a, land_b) = pick("./landing", "landing/../landing/");
            let (boards_a, boards_b) = pick("boards/sub/", "boards//sub");
            let (glob_a, glob_b) = pick("boards/*/", "boards/*");
            let (board_home_a, board_home_b) =
                pick("./boards/sub/home.html", "boards//sub/../sub/home.html");
            let (shots_a, shots_b) = pick("./shots", "shots/");
            let (now_a, now_b) = pick("now/", "./now");
            let (web_map_a, _) = pick("./web/map.json", "web//map.json");
            let (web_base_a, _) = pick("web/", "./web");
            let (web_shots_a, _) = pick("web//shots", "web/shots/");
            let (web_now_a, _) = pick("web/../web", "./web/");
            let (web_target_a, web_target_b) = pick("./web/target.html", "web//target.html");
            let (desk_a, desk_b) = pick("./desktop/hero.png", "desktop/../desktop/hero.png");
            let (play_a, play_b) = pick("./play", "play/");
            let (cap_store_a, cap_store_b) = pick("./caps/rival/store", "caps//rival/store/");
            let (cap_land_a, _) = pick("caps/rival/../rival/landing", "./caps/rival/landing/");
            let (cap_onb_a, _) = pick("caps/rival/onboarding/", "caps//rival/onboarding");
            let (beside_a, beside_b) = pick("./caps/rival/beside", "caps/rival//beside/");
            format!(
                r#"
app:
  name: Demo
  icon: "{icon_a}"
  store:
    sets:
      - name: Set A
        frames: "{frames_a}"
      - name: Set B
        frames: "{frames_b}"
market:
  countries: [US]
  locales: [en]
competitors:
  - name: Rival
    app_store_id: "111111"
    captures:
      store: "{cap_store_a}"
      landing: "{cap_land_a}"
      onboarding: "{cap_onb_a}"
      product: "{cap_store_b}"
      beside:
        home: ["{beside_a}", "{beside_b}"]
parts:
  brand:
    icons: ["{icon_a}", "{icon_b}", "{logo_a}", "{logo_b}"]
  links:
    - label: Spec A
      href: "{doc_a}"
    - label: Spec B
      href: "{doc_b}"
  landing:
    shots: ["{land_a}", "{land_b}"]
    assets: ["{logo_b}", "{logo_a}"]
  mobile:
    shots: "{shots_a}"
    now: "{now_a}"
    flows:
      - title: Flow
        boards: ["{board_home_a}", "{board_home_b}"]
    sections:
      - section: GlobA
        boards: "{glob_a}"
        shots: "{shots_b}"
        now: "{now_b}"
      - section: GlobB
        boards: "{glob_b}"
        shots: "{shots_a}"
        now: "{now_a}"
      - section: SubA
        boards: "{boards_a}"
        shots: "{shots_a}"
        now: "{now_a}"
        steps:
          - title: Step One
            boards: "{board_home_a}"
      - section: SubB
        boards: "{boards_b}"
        shots: "{shots_b}"
        now: "{now_b}"
        steps:
          - title: Step Two
            boards: "{board_home_b}"
  web:
    map: "{web_map_a}"
    base: "{web_base_a}"
    shots: "{web_shots_a}"
    now: "{web_now_a}"
    sections:
      - section: Main
        screens: [main]
        steps:
          - title: Web Step
            boards: "{web_target_a}"
  desktop:
    sections:
      - section: DeskA
        boards: ["{desk_a}", "{web_target_b}"]
      - section: DeskB
        boards: ["{desk_b}", "{web_target_a}"]
  store:
    frames: "{store_frames_a}"
    play: ["{play_a}", "{play_b}"]
  reference: {{}}
"#
            )
        };

        // Run both orders (A-then-B and B-then-A) and compare cached vs uncached byte-for-byte
        for swap in [false, true] {
            let spec: Spec = serde_norway::from_str(&build_yaml(swap)).unwrap();
            let cached = design_book_with_cache(&spec, root, &BuildCache::new());
            let uncached = design_book_with_cache(&spec, root, &BuildCache::uncached());
            assert_eq!(
                cached, uncached,
                "cached build diverged from uncached build for swap={swap}"
            );
        }
    }

    #[test]
    fn store_card_lookups_use_build_cache_without_repeating_disk_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        write(&root.join("cards/shared.png"), "img");
        write(&root.join("cards/own-header.png"), "img");
        write(&root.join("cards/own-search.png"), "img");

        let mut base_comps = String::new();
        let mut cards_comps = String::new();
        for i in 0..25 {
            let file = format!("cards/comp-{i}.png");
            write(&root.join(&file), "img");
            base_comps.push_str(&format!("  - name: Comp {i}\n    app_store_id: ''\n"));
            cards_comps.push_str(&format!(
                "  - name: Comp {i}\n    app_store_id: ''\n    store_cards:\n      - kind: header\n        file: {file}\n        medium: picture\n        country: US\n      - kind: header\n        file: cards/shared.png\n        medium: picture\n        country: DE\n      - kind: search\n        file: cards/shared.png\n        medium: first screenshots\n"
            ));
        }

        let base_spec: Spec = serde_norway::from_str(&format!(
            "app:\n  name: BigDemo\nmarket:\n  countries: [US, GB, DE, FR, ES]\n  locales: [en, de]\ncompetitors:\n{base_comps}"
        ))
        .unwrap();
        let cards_spec: Spec = serde_norway::from_str(&format!(
            "app:\n  name: BigDemo\n  store:\n    cards:\n      - kind: header\n        file: cards/own-header.png\n        medium: picture\n      - kind: search\n        file: cards/own-search.png\n        medium: first screenshots\nmarket:\n  countries: [US, GB, DE, FR, ES]\n  locales: [en, de]\ncompetitors:\n{cards_comps}"
        ))
        .unwrap();

        let base_cached = BuildCache::new();
        let _ = design_book_with_cache(&base_spec, root, &base_cached);
        let base_uncached = BuildCache::uncached();
        let _ = design_book_with_cache(&base_spec, root, &base_uncached);

        let cached_ctx = BuildCache::new();
        let cached_html = design_book_with_cache(&cards_spec, root, &cached_ctx);
        let uncached_ctx = BuildCache::uncached();
        let uncached_html = design_book_with_cache(&cards_spec, root, &uncached_ctx);

        assert_eq!(cached_html, uncached_html);

        // 2 own + 25 unique competitor files + 1 shared file referenced 50 times = 77 mentions across 28 distinct files.
        let cached_delta =
            cached_ctx.stats.borrow().is_file_checks - base_cached.stats.borrow().is_file_checks;
        let uncached_delta = uncached_ctx.stats.borrow().is_file_checks
            - base_uncached.stats.borrow().is_file_checks;
        assert_eq!(
            cached_delta, 28,
            "BuildCache must check each of the 28 distinct card files once"
        );
        assert_eq!(
            uncached_delta, 77,
            "uncached build visits all 77 card file mentions"
        );
    }
    fn png_file(path: &Path, w: u32, h: u32) {
        let mut bytes = vec![
            137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn design_with_icons(root: &Path, icons_yaml: &str) -> String {
        let spec: Spec = serde_norway::from_str(&format!(
            "app:\n  name: Demo\nparts:\n  icons:\n{icons_yaml}"
        ))
        .unwrap();
        let out = build(&spec, root);
        fs::read_to_string(out.join("design.html")).unwrap()
    }

    #[test]
    fn icons_rows_show_each_size_on_a_light_and_a_dark_strip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 128, 128);
        let html = design_with_icons(
            root,
            "    sizes: [16, 60]\n    sets:\n      - title: App icon\n        files: icons/*.png\n",
        );
        assert!(html.contains("<h3>app.png</h3>"), "the row names the file");
        assert!(
            html.contains("<div class=\"icsn\">Light</div>")
                && html.contains("<div class=\"icsn\">Dark</div>"),
            "each strip is named once"
        );
        assert_eq!(
            html.matches("<div class=\"icsn\">Light</div>").count(),
            1,
            "one light strip per row"
        );
        for size in [16, 60] {
            assert!(
                html.contains(&format!("{size} px")),
                "the size is under the icon"
            );
            assert!(
                html.contains(&format!("width:{size}px;height:{size}px")),
                "the css size is the real size"
            );
        }
        assert!(html.contains(".icg-l{background:#fff"), "light ground css");
        assert!(
            html.contains(".icg-d{background:#14161a"),
            "dark ground css"
        );
        assert!(html.contains("object-fit:contain"), "no scaling, no crop");
        assert!(
            html.contains("overflow-x:auto"),
            "wide sizes scroll inside their strip"
        );
        assert!(
            html.matches("<img src=\"../icons/app.png\"").count() == 4,
            "icons go through img and are never inlined"
        );
        assert!(!html.contains("<svg"), "no inlined svg");
        assert!(
            !html.contains("Smaller than"),
            "a 128 px raster is big enough at 60 px"
        );
        let key = html
            .find("data-key=\"icon-app-icon-icons/app.png\"")
            .expect("the row key comes from the file path");
        let around = &html[key - 120..key];
        assert!(
            around.contains("data-l=\"*\""),
            "icons belong to no language"
        );
        assert!(
            around.contains("data-kinds=\"live board store ref\""),
            "icons stay visible under each design type"
        );
    }

    #[test]
    fn icons_sets_have_ids_and_the_part_a_section_list() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let html = design_with_icons(
            root,
            "    sets:\n      - title: App icon\n        files: icons/app.png\n      - title: Tab bar\n        files: icons/app.png\n",
        );
        assert!(
            html.contains("<h2 class=\"g\" id=\"ic-app-icon\">App icon</h2>"),
            "the set has an id"
        );
        assert!(
            html.contains("<a href=\"#ic-app-icon\">App icon</a>"),
            "the section list links it"
        );
        assert!(
            html.contains("<a href=\"#ic-tab-bar\">Tab bar</a>"),
            "the second set is linked"
        );
    }

    #[test]
    fn icons_smaller_raster_is_marked_only_when_both_sides_are_smaller() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/small.png"), 16, 16);
        png_file(&root.join("icons/wide.png"), 100, 30);
        write(&root.join("icons/vector.svg"), "<svg xmlns=\"x\"></svg>");
        write(&root.join("icons/broken.png"), "not a png at all");
        let html = design_with_icons(
            root,
            "    sizes: [60]\n    sets:\n      - title: T\n        files: icons/*\n",
        );
        let row = |name: &str| {
            let at = html
                .find(&format!("<h3>{name}</h3>"))
                .unwrap_or_else(|| panic!("{name} row"));
            let end = html[at + 1..]
                .find("<div class=\"row icrow\"")
                .map(|x| at + 1 + x)
                .unwrap_or(html.len());
            &html[at..end]
        };
        assert!(
            row("small.png").contains("60 px · Smaller than 60 px"),
            "16x16 at 60 px is marked"
        );
        assert!(
            !row("wide.png").contains("Smaller than"),
            "100x30 at 60 px is not enlarged: the larger side decides"
        );
        assert!(
            !row("vector.svg").contains("Smaller than"),
            "svg is never marked"
        );
        assert!(
            !row("broken.png").contains("Smaller than"),
            "an unreadable file shows without the mark"
        );
    }

    #[test]
    fn icons_set_sizes_win_over_the_part_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 512, 512);
        let html = design_with_icons(
            root,
            "    sizes: [16, 120]\n    sets:\n      - title: Small\n        sizes: [29]\n        files: icons/*.png\n",
        );
        assert!(html.contains("29 px"), "the set sizes win");
        assert!(
            !html.contains("16 px"),
            "part sizes do not apply to the set"
        );
        assert!(
            !html.contains("120 px"),
            "part sizes do not apply to the set"
        );
    }

    #[test]
    fn icons_unmatched_entries_empty_sets_and_bad_sizes_are_named() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  icons:\n    sizes: [16, 0, 30.5]\n    sets:\n      - title: Mixed\n        files: [icons/app.png, icons/none-*.png]\n      - title: Empty\n        files: []\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        for want in [
            "parts.icons.sets.files: no match: icons/none-*.png",
            "parts.icons.sets: no files in \"Empty\"",
            "parts.icons.sizes: not a whole size from 1 to 1024: 0",
            "parts.icons.sizes: not a whole size from 1 to 1024: 30.5",
        ] {
            assert!(
                html.contains(&want.replace('"', "&#34;")),
                "the book names: {want}"
            );
            assert!(
                report.problems.iter().any(|x| x == want),
                "the build problems carry: {want} — got {:?}",
                report.problems
            );
        }
        assert!(html.contains("16 px"), "valid sizes still apply");
        assert!(
            html.contains("<h3>app.png</h3>"),
            "matching entries still render"
        );
        let bare: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  icons: {}\n").unwrap();
        let report = build_report(&bare, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("parts.icons.sets: no sets"),
            "icons: {{}} gives one line"
        );
        assert!(report
            .problems
            .iter()
            .any(|x| x == "parts.icons.sets: no sets"));
    }

    #[test]
    fn icons_part_is_only_in_the_switch_when_the_yaml_has_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let without: Spec = serde_norway::from_str("app:\n  name: Demo\n").unwrap();
        let out = build(&without, root);
        let plain = fs::read_to_string(out.join("design.html")).unwrap();
        assert!(
            !plain.contains("value=\"icons\""),
            "no icons radio without parts.icons"
        );
        let html = design_with_icons(
            root,
            "    sets:\n      - title: T\n        files: icons/*.png\n",
        );
        assert!(
            html.contains("value=\"icons\""),
            "the radio is in the switch"
        );
        assert!(
            html.contains("pi: \"icons\""),
            "the part script knows the icons pane"
        );
    }

    #[test]
    fn icons_text_is_escaped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let html = design_with_icons(
            root,
            "    sets:\n      - title: \"<script>alert(1)</script>\"\n        note: \"<b>note</b>\"\n        files: icons/*.png\n",
        );
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "the title is escaped"
        );
        assert!(!html.contains("<b>note</b>"), "the note is escaped");
        assert!(html.contains("&#60;script&#62;"), "escaped title present");
    }

    fn design_with_system(root: &Path, system_yaml: &str, extra: &str) -> String {
        let yaml = if system_yaml.is_empty() {
            format!("app:\n  name: Demo\n{extra}parts:\n  system: {{}}\n")
        } else {
            format!("app:\n  name: Demo\n{extra}parts:\n  system:\n{system_yaml}")
        };
        let spec: Spec = serde_norway::from_str(&yaml).unwrap();
        let out = build(&spec, root);
        fs::read_to_string(out.join("design.html")).unwrap()
    }

    #[test]
    fn system_colours_show_light_and_dark_swatches_with_values_as_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: Background, light: \"#F7F6F2\", dark: \"#17191C\", note: Behind everything}\n      - {name: Accent, light: \"#1E6B3C\"}\n",
            "",
        );
        assert!(
            html.contains("background:#F7F6F2"),
            "the light hex reaches the swatch style"
        );
        assert!(
            html.contains("background:#17191C"),
            "the dark hex reaches the swatch style"
        );
        assert!(html.contains(">#F7F6F2</div>"), "the light value is text");
        assert!(html.contains(">#17191C</div>"), "the dark value is text");
        assert!(html.contains("Behind everything"), "the note shows");
        let accent = html.find(">Accent</h3>").expect("the accent row");
        assert!(
            html[accent..accent + 700].contains(">same</div>"),
            "without a dark value the dark cell says same"
        );
    }

    #[test]
    fn system_colours_without_hex_are_text_without_a_swatch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: Odd, light: \"red;evil:1\"}\n",
            "",
        );
        assert!(
            !html.contains("background:red"),
            "no style attribute for a non-hex"
        );
        assert!(html.contains("red;evil:1"), "the value is shown as text");
        let row = html.find(">Odd</h3>").unwrap();
        assert!(
            !html[row..row + 400].contains("class=\"swatch\" style"),
            "no swatch without a valid hex"
        );
    }

    #[test]
    fn system_text_colours_carry_the_wcag_contrast_ratio() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: Background, light: \"#FFFFFF\", dark: \"#000000\"}\n      - {name: Ink, light: \"#000000\", dark: \"#FFFFFF\"}\n      - {name: Accent, light: \"#1E6B3C\"}\n",
            "",
        );
        let ink = html.find(">Ink</h3>").expect("the ink row");
        let row = &html[ink..ink + 1500];
        assert_eq!(
            row.matches("21.0:1").count(),
            2,
            "black on white and white on black are 21.0"
        );
        let accent = html.find(">Accent</h3>").unwrap();
        assert!(
            !html[accent..accent + 700].contains(":1</div>"),
            "colours without text or ink in the name carry no ratio"
        );
        let no_bg = design_with_system(
            root,
            "    colours:\n      - {name: Ink, light: \"#000000\"}\n",
            "",
        );
        assert!(
            !no_bg.contains(":1</div>"),
            "no ratio without a background colour"
        );
    }

    #[test]
    fn system_type_styles_render_in_their_own_shape_with_values_as_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    type:\n      - {name: Title, family: Montserrat, size: 28, weight: 700, line: 1.2, sample: \"Snap a plate\"}\n",
            "",
        );
        assert!(html.contains("font-size:28px"), "own size");
        assert!(html.contains("font-weight:700"), "own weight");
        assert!(html.contains("line-height:1.2"), "own line height");
        assert!(
            html.contains("font-family:&#39;Montserrat&#39;"),
            "the family"
        );
        assert!(html.contains("Snap a plate"), "the sample");
        assert!(
            html.contains("Montserrat · 28 px · 700 · 1.2"),
            "the values as text"
        );
        assert!(
            !html.contains("fonts.googleapis"),
            "no font is loaded from the network"
        );
    }

    #[test]
    fn system_empty_object_shows_the_direction_answers_unnamed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "",
            "direction:\n  colours: [\"#FFFFFF\", \"#EEEEEE\", \"#171717\"]\n  type: Montserrat\n",
        );
        assert!(
            html.contains("background:#FFFFFF"),
            "direction colours show"
        );
        assert!(!html.contains(">Background</h3>"), "they are unnamed");
        assert!(
            html.contains("font-family:&#39;Montserrat&#39;"),
            "the direction type shows"
        );
        let bare: Spec = serde_norway::from_str("app:\n  name: Demo\n").unwrap();
        let out = build(&bare, root);
        let plain = fs::read_to_string(out.join("design.html")).unwrap();
        assert!(
            !plain.contains("value=\"system\""),
            "no system radio without parts.system"
        );
        assert!(
            html.contains("value=\"system\""),
            "the radio is in the switch with parts.system"
        );
        assert!(
            html.contains("ps: \"system\""),
            "the part script knows the pane"
        );
    }

    #[test]
    fn system_text_is_escaped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: \"<script>x</script>\", light: \"#FFF\", note: \"<b>n</b>\"}\n",
            "",
        );
        assert!(!html.contains("<script>x</script>"), "the name is escaped");
        assert!(html.contains("&#60;script&#62;"), "escaped name present");
    }

    #[test]
    fn system_contrast_only_for_whole_text_or_ink_words() {
        for (name, want) in [
            ("Text muted", true),
            ("ink-2", true),
            ("textMuted", true),
            ("ink2", true),
            ("Ink", true),
            ("Pink", false),
            ("Link", false),
            ("Context", false),
            ("Pink2", false),
        ] {
            assert_eq!(is_text_or_ink(name), want, "{name}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: Background, light: \"#FFFFFF\"}\n      - {name: Pink, light: \"#000000\"}\n      - {name: Link, light: \"#000000\"}\n",
            "",
        );
        assert!(!html.contains(":1</div>"), "Pink and Link carry no ratio");
    }

    #[test]
    fn system_contrast_needs_opaque_hexes_and_is_cut_not_rounded() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    colours:\n      - {name: Background, light: \"#FFFFFF\"}\n      - {name: Ink, light: \"#777777\"}\n      - {name: Text alpha, light: \"#000000FF\"}\n",
            "",
        );
        let ink = html.find(">Ink</h3>").expect("ink row");
        assert!(
            html[ink..ink + 900].contains("4.4:1"),
            "#777777 on white is 4.47, cut to 4.4, never rounded to 4.5"
        );
        assert!(
            !html[ink..ink + 900].contains("4.5:1"),
            "4.46 must not read as 4.5"
        );
        let alpha = html.find(">Text alpha</h3>").expect("alpha row");
        assert!(
            !html[alpha..alpha + 900].contains(":1</div>"),
            "a colour with an alpha channel shows no ratio"
        );
    }

    #[test]
    fn system_font_lists_quote_each_name_but_generic_families() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let html = design_with_system(
            root,
            "    type:\n      - {name: Body, family: \"Inter, system-ui, sans-serif\", size: 16}\n",
            "",
        );
        assert!(
            html.contains("font-family:&#39;Inter&#39;, system-ui, sans-serif"),
            "each name quoted, generics bare: {}",
            &html[html.find("font-family").unwrap_or(0)
                ..html.len().min(html.find("font-family").unwrap_or(0) + 120)]
        );
    }

    #[test]
    fn system_type_numbers_out_of_range_are_text_only_and_named() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    type:\n      - {name: Big, family: Inter, size: 500, weight: 0, line: 6}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            !html.contains("font-size:500px"),
            "no style for a size above 400"
        );
        assert!(!html.contains("font-weight:0"), "no style for weight 0");
        assert!(
            !html.contains("line-height:6"),
            "no style for a line above 5"
        );
        assert!(html.contains("500 px"), "the value is still shown as text");
        for want in [
            "parts.system.type.size: not a number in range: 500",
            "parts.system.type.weight: not a number in range: 0",
            "parts.system.type.line: not a number in range: 6",
        ] {
            assert!(html.contains(want), "the book names: {want}");
            assert!(
                report.problems.iter().any(|x| x == want),
                "the build problems carry: {want} — {:?}",
                report.problems
            );
        }
    }

    #[test]
    fn system_malformed_colours_and_type_are_named_and_keys_are_unique() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    colours:\n      - {name: Accent, light: \"#111111\"}\n      - {name: Accent, light: \"#222222\"}\n      - {name: Nolight}\n      - just a string\n    type:\n      - {name: T, family: Inter}\n      - {name: T, family: Inter}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        for want in [
            "parts.system.colours: no light in \"Nolight\"",
            "parts.system.colours: entry 4 is no mapping",
        ] {
            assert!(
                html.contains(&want.replace('"', "&#34;")),
                "the book names: {want}"
            );
            assert!(
                report.problems.iter().any(|x| x == want),
                "the build problems carry: {want} — {:?}",
                report.problems
            );
        }
        assert!(html.contains("system-colour-accent\""), "first key");
        assert!(
            html.contains("system-colour-accent-2\""),
            "the duplicate gets a number"
        );
        assert!(html.contains("system-type-t\""), "first type key");
        assert!(
            html.contains("system-type-t-2\""),
            "the duplicate type gets a number"
        );
        let notalist: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    colours: nope\n    type: nope\n",
        )
        .unwrap();
        let report = build_report(&notalist, root);
        assert!(report
            .problems
            .iter()
            .any(|x| x == "parts.system.colours: not a list"));
        assert!(report
            .problems
            .iter()
            .any(|x| x == "parts.system.type: not a list"));
    }

    #[test]
    fn icons_sets_of_one_name_get_unique_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let html = design_with_icons(
            root,
            "    sets:\n      - title: Same\n        files: icons/app.png\n      - title: Same\n        files: icons/app.png\n",
        );
        assert!(html.contains("id=\"ic-same\""), "first set id");
        assert!(
            html.contains("id=\"ic-same-2\""),
            "the duplicate set gets a number"
        );
        assert!(
            html.contains("href=\"#ic-same-2\""),
            "the section list links both"
        );
    }

    #[test]
    fn system_tokens_read_custom_properties_for_light_and_dark() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("boards/board.css"),
            "/* --fake: #000000; */\n:root{\n  --background: #F7F6F2;\n  --ink: #17191C;\n  --gutter: 24px;\n}\n@media (prefers-color-scheme: dark){\n  :root{\n    --background: #17191C;\n    --ink: #F7F6F2;\n  }\n}\n.x{content: \"}a--bad: #111111\"}\n",
        );
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: boards/board.css\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("background:#F7F6F2"),
            "the light token is a swatch"
        );
        assert!(
            html.contains(">#17191C</div>"),
            "the dark token value is text"
        );
        assert!(!html.contains("#000000"), "comments are not parsed");
        assert!(!html.contains("#111111"), "strings are not parsed");
        assert!(
            !html.contains("<h3>gutter</h3>"),
            "non-hex values are left out"
        );
        let line = "parts.system.tokens: 1 values skipped, no hex colour";
        assert!(html.contains(line), "the count line shows");
        assert!(
            report.problems.iter().any(|x| x == line),
            "the count is a build problem"
        );
        let missing: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: boards/none.css\n",
        )
        .unwrap();
        let report = build_report(&missing, root);
        assert!(
            report
                .problems
                .iter()
                .any(|x| x == "parts.system.tokens: file not found: boards/none.css"),
            "a missing file names the field: {:?}",
            report.problems
        );
    }

    #[test]
    fn system_tokens_dark_variants_and_yaml_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--accent:#111111;--brand:#555555;--ink:#777777}\n[data-theme=\"dark\"]{--brand:#666666}\n.dark{--ink:#333333}\nhtml{--surface:#444444}\n",
        );
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n    colours:\n      - {name: Accent, light: \"#1E6B3C\", note: wins}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("background:#1E6B3C"),
            "the yaml entry wins over the token"
        );
        assert!(
            !html.contains("background:#111111"),
            "the token does not override the entry"
        );
        assert!(html.contains("wins"), "the entry may add its note");
        assert!(
            html.contains(">#666666</div>"),
            "a data-theme dark value pairs with the light token"
        );
        let ink = html
            .find(">ink</h3>")
            .or_else(|| html.find(">Ink</h3>"))
            .expect("ink row");
        assert!(
            html[ink..ink + 700].contains(">#333333</div>"),
            ".dark holds dark values"
        );
        assert!(
            html.contains(">#444444</div>"),
            "html selectors count as light"
        );
    }

    #[test]
    fn system_entry_on_a_dark_only_token_keeps_its_row() {
        // point 1: reported and dropped only when no light AND nothing taken from a token
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            "@media (prefers-color-scheme: dark){:root{--onlydark:#333333}}\n",
        );
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n    colours:\n      - {name: onlydark, note: \"for the dark side\"}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("system-colour-onlydark"),
            "the inherited dark-only entry keeps its row"
        );
        assert!(html.contains("not set"), "its light side says not set");
        assert!(html.contains("#333333"), "its dark value shows");
        assert!(html.contains("for the dark side"), "its note shows");
        assert!(
            !report.problems.iter().any(|p| p.contains("no light")),
            "an inherited entry is no problem: {:?}",
            report.problems
        );
    }

    #[test]
    fn system_one_token_per_entry_exact_first_then_without_case() {
        // point 2: both sides come from the one token the entry names;
        // only that token's own row is hidden
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--Brand:#111111}\n.dark{--brand:#222222}\n",
        );
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n    colours:\n      - {name: brand}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        let start = html
            .find("data-key=\"system-colour-brand\"")
            .expect("the entry row");
        let rest = &html[start..];
        let end = rest[10..]
            .find("<div class=\"row syscrow\"")
            .map(|i| i + 10)
            .unwrap_or(rest.len());
        let row = &rest[..end];
        assert!(
            row.contains("not set"),
            "the exact token is the dark-only one, its light is not set: {row}"
        );
        assert!(
            row.contains("#222222"),
            "both sides come from the one exact token: {row}"
        );
        assert!(
            !row.contains("#111111"),
            "the without-case token does not leak in: {row}"
        );
        assert!(
            html.contains(">Brand</h3>"),
            "only the claimed token's row is hidden, the other casing keeps its own"
        );
        assert!(
            html.contains("#111111"),
            "the without-case token still shows its value"
        );
    }

    #[test]
    fn contrast_ratio_follows_wcag_2() {
        assert_eq!(
            contrast_ratio("#000000", "#FFFFFF").map(|r| (r * 10.0).round() / 10.0),
            Some(21.0)
        );
        assert_eq!(
            contrast_ratio("#FFFFFF", "#FFFFFF").map(|r| (r * 10.0).round() / 10.0),
            Some(1.0)
        );
        assert!(
            contrast_ratio("red", "#FFFFFF").is_none(),
            "non-hex gives nothing"
        );
        assert_eq!(
            contrast_ratio("#000", "#FFF").map(|r| (r * 10.0).round() / 10.0),
            Some(21.0),
            "short hex works"
        );
    }

    #[test]
    fn raster_size_reads_png_jpg_and_ico_headers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("a.png"), 120, 60);
        assert_eq!(raster_size(&root.join("a.png")), Some((120, 60)));
        let mut ico = vec![0u8, 0, 1, 0, 1, 0, 16, 32];
        ico.extend_from_slice(&[0u8; 8]);
        fs::write(root.join("a.ico"), &ico).unwrap();
        assert_eq!(raster_size(&root.join("a.ico")), Some((16, 32)));
        let mut zero_ico = vec![0u8, 0, 1, 0, 1, 0, 0, 0];
        zero_ico.extend_from_slice(&[0u8; 8]);
        fs::write(root.join("z.ico"), &zero_ico).unwrap();
        assert_eq!(
            raster_size(&root.join("z.ico")),
            Some((256, 256)),
            "zero means 256"
        );
        let mut multi = vec![0u8, 0, 1, 0, 2, 0];
        multi.extend_from_slice(&[16, 16]);
        multi.extend_from_slice(&[0u8; 14]);
        multi.extend_from_slice(&[48, 48]);
        multi.extend_from_slice(&[0u8; 14]);
        fs::write(root.join("multi.ico"), &multi).unwrap();
        assert_eq!(
            raster_size(&root.join("multi.ico")),
            Some((48, 48)),
            "the largest entry of the directory counts"
        );
        assert_eq!(raster_size(&root.join("missing.png")), None);
    }

    #[test]
    fn token_rule_theme_table() {
        let (l, d, b, n) = ((true, false), (false, true), (true, true), (false, false));
        let cases: &[(&[&str], (bool, bool))] = &[
            (&[":root"], l),
            (&["html"], l),
            (&[":root, html"], l),
            (&[".dark"], d),
            (&[":root.dark"], d),
            (&["[data-theme=dark]"], d),
            (&["[data-theme=\"dark\"]"], d),
            (&[":root[data-theme=dark]"], d),
            (&["html[data-theme=dark]"], d),
            (&["@media (prefers-color-scheme: dark)", ":root"], d),
            (
                &[
                    "@media (prefers-color-scheme: dark)",
                    ":root:not([data-theme=light])",
                ],
                d,
            ),
            (
                &["@media (prefers-color-scheme: dark)", ":root:not(.light)"],
                d,
            ),
            (&["@media (prefers-color-scheme: light)", ":root"], l),
            (&["@media print", ":root"], n),
            (&["@media (min-width: 500px)", ":root"], n),
            (&["@media (prefers-contrast: more)", ":root"], n),
            (
                &[
                    "@media (prefers-color-scheme: dark) and (min-width: 100px)",
                    ":root",
                ],
                n,
            ),
            (&["@supports (display: grid)", ":root"], n),
            (&["@layer tokens", ":root"], l),
            (
                &[
                    "@layer tokens",
                    "@media (prefers-color-scheme: dark)",
                    ":root",
                ],
                d,
            ),
            (&[".dark .promo"], n),
            (&[".promo"], n),
            (&[".darkness"], n),
            (&[":root:not([data-theme=light])"], n),
            (&[":root:not([data-theme=\"dark\"])"], n),
            (&["@media print", ".dark"], n),
            // a list with both roots gives the value to both sides
            (&[":root, .dark"], b),
            (&["html, :root[data-theme=dark]"], b),
            // a rule nested in another selector is not read
            (&[".promo", ":root"], n),
            (&[".promo", ".dark"], n),
            (
                &[".promo", "@media (prefers-color-scheme: dark)", ":root"],
                n,
            ),
            // the at-rule nested in the root itself is read as its media says
            (&[":root", "@media (prefers-color-scheme: dark)"], d),
            (&[":root", "@media (prefers-color-scheme: light)"], l),
            (&[":root", "@media print"], n),
            // a refused at-rule stays refused whatever follows inside it
            (
                &[
                    "@media print",
                    "@media (prefers-color-scheme: dark)",
                    ":root",
                ],
                n,
            ),
            (
                &[
                    "@supports (display: grid)",
                    "@media (prefers-color-scheme: dark)",
                    ":root",
                ],
                n,
            ),
            // light inside dark or dark inside light is a contradiction: not read
            (
                &[
                    "@media (prefers-color-scheme: dark)",
                    "@media (prefers-color-scheme: light)",
                    ":root",
                ],
                n,
            ),
            (
                &[
                    "@media (prefers-color-scheme: light)",
                    "@media (prefers-color-scheme: dark)",
                    ":root",
                ],
                n,
            ),
            // the same colour-scheme query inside itself is not a contradiction
            (
                &[
                    "@media (prefers-color-scheme: dark)",
                    "@media (prefers-color-scheme: dark)",
                    ":root",
                ],
                d,
            ),
        ];
        for (chain, want) in cases {
            let owned: Vec<String> = chain.iter().map(|x| x.to_string()).collect();
            assert_eq!(rule_theme(&owned), *want, "chain {chain:?}");
        }
    }

    #[test]
    fn system_tokens_dark_only_shows_and_the_dark_column_is_honest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--ink:#111111}\n@media (prefers-color-scheme: dark){:root{--onlydark:#333333}}\n",
        );
        let spec: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n")
                .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("<h3>onlydark</h3>"),
            "the dark-only token shows"
        );
        assert!(html.contains("not set"), "its light cell says not set");
        assert!(html.contains("#333333"), "its dark value shows");
        // a file with a dark rule: a token without own dark says same
        assert!(
            html.contains(">same</div>"),
            "ink has a dark rule in the file"
        );

        write(&root.join("b.css"), ":root{--ink:#111111}\n");
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert_eq!(
            html.matches("no dark rule was read in this file").count(),
            1,
            "the dark column says it once"
        );
        assert!(
            !html.contains(">same</div>"),
            "without a dark rule nothing claims same"
        );
        assert!(
            !html.contains("Contrast with background"),
            "no contrast is computed for a missing dark side"
        );
    }

    #[test]
    fn system_background_exact_case_wins_for_contrast() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--Background:#000000;--background:#ffffff;--ink:#111111}\n",
        );
        let spec: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n")
                .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("Contrast with background 18.8:1"),
            "the exact lowercase background is white, so ink gets 18.8:1"
        );
        assert!(
            !html.contains("Contrast with background 1.1:1"),
            "the capitalised black token must not win first"
        );
    }

    #[test]
    fn system_colour_states_table() {
        // one state per colour and side: css text in, light cell / dark cell / ratio out
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n")
                .unwrap();
        let build = |css: &str| {
            write(&root.join("b.css"), css);
            let report = build_report(&spec, root);
            fs::read_to_string(report.out.join("design.html")).unwrap()
        };
        let cell_of = |html: &str, token: &str| -> (String, String) {
            // the row of one token: both cells, in order
            let key = format!("system-colour-{token}");
            let start = html
                .find(&format!("data-key=\"{key}\""))
                .unwrap_or_else(|| {
                    panic!("no row for {token}:\n{}", &html[..html.len().min(2000)])
                });
            let row = &html[start..start + 4000.min(html.len() - start)];
            (row.to_string(), row.to_string())
        };

        // Hex: both sides hex, ratio on both sides
        let html = build(":root{--background:#ffffff;--ink:#111111}\n@media (prefers-color-scheme: dark){:root{--background:#000000;--ink:#eeeeee}}\n");
        assert_eq!(
            html.matches("Contrast with background").count(),
            2,
            "only text or ink words carry a ratio, here on both sides"
        );
        assert!(!html.contains(">same</div>"));

        // Text: a declared non-hex wins for its side, no swatch, no ratio there
        let html = build(":root{--background:#ffffff;--ink:#111111}\n.dark{--ink:rgb(0 0 0)}\n");
        let (row, _) = cell_of(&html, "ink");
        assert!(
            row.contains(">rgb(0 0 0)</div>"),
            "the dark side shows the declared text"
        );
        let dark = row.split("sysl\">Dark").nth(1).unwrap_or("");
        assert!(
            !dark.contains("swatch"),
            "a text side has no swatch: {dark}"
        );
        assert!(
            !dark.contains("Contrast with background"),
            "a text side has no ratio"
        );
        let light = row.split("sysl\">Light").nth(1).unwrap();
        let light = light.split("sysl\">Dark").next().unwrap();
        assert!(
            light.contains("Contrast with background"),
            "the hex light side keeps its ratio"
        );

        // Same: dark rules read but none declares ink; the ratio uses the light value
        let html = build(":root{--background:#ffffff;--ink:#111111}\n@media (prefers-color-scheme: dark){:root{--background:#000000}}\n");
        let (row, _) = cell_of(&html, "ink");
        assert!(row.contains(">same</div>"), "the dark cell says same");
        let dark = row.split("sysl\">Dark").nth(1).unwrap_or("");
        assert!(
            dark.contains("Contrast with background"),
            "same still carries a ratio from the light value"
        );
        // luminance of #111111 against #000000 truncates to 1.1:1
        assert!(
            dark.contains("1.1:1"),
            "the same-side ratio is light value against dark background: {dark}"
        );

        // Unknown: no dark rule read at all; the dark cell stays empty and carries no ratio
        let html = build(":root{--background:#ffffff;--ink:#111111}\n");
        assert!(
            html.contains("no dark rule was read in this file"),
            "the file says it once"
        );
        let (row, _) = cell_of(&html, "ink");
        let dark = row.split("sysl\">Dark").nth(1).unwrap_or("");
        assert!(
            !dark.contains("same") && !dark.contains("swatch") && !dark.contains("#111111"),
            "the unknown dark cell is empty: {dark}"
        );
        assert!(
            !dark.contains("Contrast with background"),
            "no ratio for an unknown side"
        );

        // NotSet: a dark-only token's light cell says not set
        let html = build(":root{--background:#ffffff}\n@media (prefers-color-scheme: dark){:root{--onlydark:#333333}}\n");
        let (row, _) = cell_of(&html, "onlydark");
        assert!(
            row.contains("not set"),
            "the light cell of a dark-only token"
        );

        // both-roots list feeds both sides
        let html = build(":root, .dark{--background:#ffffff;--ink:#111111}\n");
        let (row, _) = cell_of(&html, "ink");
        assert!(!row.contains(">same</div>"), "both sides are truly set");
        let dark = row.split("sysl\">Dark").nth(1).unwrap_or("");
        assert!(
            dark.contains("#111111"),
            "the dark side has its own value: {dark}"
        );

        // the dark media nested inside :root itself is read as dark
        let html = build(":root{--background:#ffffff;--ink:#111111;@media (prefers-color-scheme: dark){--ink:#eeeeee}}\n");
        let (row, _) = cell_of(&html, "ink");
        let dark = row.split("sysl\">Dark").nth(1).unwrap_or("");
        assert!(
            dark.contains("#eeeeee"),
            "the nested dark media declares the dark side: {dark}"
        );

        // a token nested in another selector is not read anywhere
        let html = build(":root{--background:#ffffff}\n.promo{:root{--ink:#111111}}\n");
        assert!(
            !html.contains("system-colour-ink"),
            "ink inside another selector never lands"
        );
    }

    #[test]
    fn system_tokens_counts_cover_read_rules_and_unread_hex() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--ink:#111111;--pad:4px}\n.x{--y:4px;--z:#ff0000}\n@media print{:root{--p:#00ff00}}\n",
        );
        let spec: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n")
                .unwrap();
        let report = build_report(&spec, root);
        for line in [
            "parts.system.tokens: 1 values skipped, no hex colour",
            "parts.system.tokens: 2 hex values in rules that are not read",
        ] {
            assert!(
                report.problems.iter().any(|x| x == line),
                "the build problems carry: {line} — {:?}",
                report.problems
            );
        }
    }

    #[test]
    fn system_hex_colours_have_exactly_3_4_6_or_8_digits() {
        for valid in ["#abc", "#abcd", "#a1b2c3", "#a1b2c3d4"] {
            assert!(HEX_COLOR_RE.is_match(valid), "{valid} is a colour");
        }
        for invalid in ["#ab", "#abcde", "#a1b2c3d", "#abcdefg"] {
            assert!(!HEX_COLOR_RE.is_match(invalid), "{invalid} is not");
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    colours:\n      - {name: Bad, light: \"#12345\"}\n      - {name: Good, light: \"#123456\"}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            !html.contains("style=\"background:#12345\""),
            "a five-digit hex reaches no style"
        );
        assert!(
            html.contains("background:#123456"),
            "a six-digit hex is a swatch"
        );
    }

    #[test]
    fn icons_keys_hold_the_set_slug_and_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        png_file(&root.join("icons/app.png"), 32, 32);
        let html = design_with_icons(
            root,
            "    sets:\n      - title: One\n        files: icons/app.png\n      - title: Two\n        files: icons/app.png\n",
        );
        assert!(
            html.contains("data-key=\"icon-one-icons/app.png\""),
            "the first set's row is linkable"
        );
        assert!(
            html.contains("data-key=\"icon-two-icons/app.png\""),
            "the same file in the second set has its own key"
        );
    }

    #[test]
    fn parts_of_the_wrong_shape_are_named_and_true_is_the_empty_object() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let list: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  icons:\n    - a/one.svg\n")
                .unwrap();
        let report = build_report(&list, root);
        assert!(
            report
                .problems
                .iter()
                .any(|x| x == "parts.icons: not a mapping"),
            "a list shape is named: {:?}",
            report.problems
        );
        let truthy: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system: true\n").unwrap();
        let report = build_report(&truthy, root);
        assert!(
            !report
                .problems
                .iter()
                .any(|x| x == "parts.system: not a mapping"),
            "true is the empty object, no line"
        );
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("value=\"system\""),
            "system: true renders the part like an empty object"
        );
        let negative: Spec =
            serde_norway::from_str("app:\n  name: Demo\nparts:\n  system: false\n").unwrap();
        let report = build_report(&negative, root);
        assert!(
            !report
                .problems
                .iter()
                .any(|x| x.starts_with("parts.system")),
            "false stays silent"
        );
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(!html.contains("value=\"system\""), "false renders no part");
    }

    #[test]
    fn system_cells_are_named_and_the_ratio_speaks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    colours:\n      - {name: Background, light: \"#ffffff\"}\n      - {name: Ink, light: \"#111111\"}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("<div class=\"sysl\">Light</div>"),
            "the light column is named"
        );
        assert!(
            html.contains("<div class=\"sysl\">Dark</div>"),
            "the dark column is named"
        );
        assert!(
            html.contains("Contrast with background "),
            "the ratio says what it is"
        );
    }

    #[test]
    fn system_family_lists_gain_a_generic_fallback_and_first_named_is_probed() {
        assert_eq!(
            css_family_list("Montserrat"),
            "'Montserrat', system-ui, sans-serif"
        );
        assert_eq!(
            css_family_list("Montserrat, sans-serif"),
            "'Montserrat', sans-serif"
        );
        assert_eq!(css_family_list("system-ui"), "system-ui");
        assert_eq!(
            first_named_family("Montserrat, sans-serif").as_deref(),
            Some("Montserrat")
        );
        assert_eq!(first_named_family("system-ui"), None);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    type:\n      - {name: T, family: Montserrat}\n      - {name: G, family: \"system-ui, sans-serif\"}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("data-font=\"Montserrat\""),
            "a concrete first family is probed"
        );
        assert!(
            !html.contains("data-font=\"system-ui\""),
            "a generic first family is not"
        );
        assert!(
            html.contains("font-family:&#39;Montserrat&#39;, system-ui, sans-serif"),
            "the fallback closes the list"
        );
    }

    #[test]
    fn system_entry_without_light_inherits_token_values_and_adds_its_note() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("b.css"),
            ":root{--muted:#666666}\n@media (prefers-color-scheme: dark){:root{--muted:#999999}}\n",
        );
        let spec: Spec = serde_norway::from_str(
            "app:\n  name: Demo\nparts:\n  system:\n    tokens: b.css\n    colours:\n      - {name: muted, note: Secondary text}\n      - {name: unknown}\n",
        )
        .unwrap();
        let report = build_report(&spec, root);
        let html = fs::read_to_string(report.out.join("design.html")).unwrap();
        assert!(
            html.contains("#666666"),
            "the entry inherits the light token"
        );
        assert!(
            html.contains("#999999"),
            "the entry inherits the dark token"
        );
        assert!(html.contains("Secondary text"), "and adds its note");
        assert!(
            report
                .problems
                .iter()
                .any(|x| x == "parts.system.colours: no light in \"unknown\""),
            "a name no token has is still a problem: {:?}",
            report.problems
        );
    }
}
