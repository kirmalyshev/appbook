use crate::books::{
    board_source_files, boards, book_dir, capture_error_path, capture_is_older, desktop_images,
    file_mtime_ms, site_landing_inventory, site_shot_path, Board, SiteInventory,
};
use crate::detect::HttpGet;
use crate::spec::{get, http_url, slug, string_list, Spec};
use base64::Engine;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tungstenite::{client, Message, WebSocket};

const CHROME_VERSION: &str = "156.0.8078.4";
const MAX_DEVICE_HEIGHT: u32 = 16384;
const LOAD_TIMEOUT_MS: u64 = 15_000;

fn duration_env_ms(name: &str, default_ms: u64) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|x| x.parse::<u64>().ok())
        .filter(|x| *x > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(default_ms))
}

pub fn stale(b: &Board, out: &Path) -> bool {
    let shot = file_mtime_ms(&out.join(&b.shot));
    if shot == 0 {
        return true;
    }
    let board = board_source_files(&b.file)
        .iter()
        .map(|f| file_mtime_ms(f))
        .max()
        .unwrap_or(0);
    capture_is_older(board, shot, 0)
}

fn chrome_platform() -> (&'static str, &'static str) {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return ("linux64", "chrome-linux64/chrome");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return (
        "mac-x64",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return (
        "mac-arm64",
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    );
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return ("win64", "chrome-win64/chrome.exe");
    #[allow(unreachable_code)]
    ("linux64", "chrome-linux64/chrome")
}

fn pinned_chrome_in(cache_root: &Path) -> PathBuf {
    let (_, exe) = chrome_platform();
    cache_root
        .join("appbook")
        .join("chrome")
        .join(CHROME_VERSION)
        .join(exe)
}

fn chrome_for_testing_available() -> bool {
    cfg!(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))
}

fn path_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    true
}

fn system_chromium() -> Option<PathBuf> {
    let names = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ];
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        for name in names {
            let path = dir.join(name);
            if path_executable(&path) {
                return Some(path);
            }
        }
    }
    None
}

pub fn pinned_chrome_path() -> PathBuf {
    pinned_chrome_in(&dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")))
}

fn ensure_chromium_in(
    cache_root: &Path,
    log: &mut dyn FnMut(&str),
    download: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<PathBuf, String> {
    let exe = pinned_chrome_in(cache_root);
    if exe.exists() {
        return Ok(exe);
    }
    let (platform, _) = chrome_platform();
    let url = format!("https://storage.googleapis.com/chrome-for-testing-public/{CHROME_VERSION}/{platform}/chrome-{platform}.zip");
    log(&format!(
        "Chromium not found: downloading Chrome for Testing {CHROME_VERSION} (one time, ~150 MB)"
    ));
    let bytes = download(&url)?;
    let root = cache_root
        .join("appbook")
        .join("chrome")
        .join(CHROME_VERSION);
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let tmp = root.join("chrome-download.zip");
    fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    let file = fs::File::open(&tmp).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    zip.extract(root).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if exe.exists() {
            let _ = fs::set_permissions(&exe, fs::Permissions::from_mode(0o755));
        }
    }
    if exe.exists() {
        Ok(exe)
    } else {
        Err(format!(
            "downloaded Chromium did not contain {}",
            exe.display()
        ))
    }
}

pub fn ensure_chromium(log: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("APPBOOK_CHROME") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(p);
        }
    }
    let cache_root = dirs::cache_dir().unwrap_or_else(|| PathBuf::from("."));
    let pinned = pinned_chrome_in(&cache_root);
    if pinned.exists() {
        return Ok(pinned);
    }
    if !chrome_for_testing_available() {
        if let Some(path) = system_chromium() {
            return Ok(path);
        }
        return Err("linux-arm64 has no Chrome for Testing build: install chromium or google-chrome so it is on PATH, or set APPBOOK_CHROME to a Chromium binary".into());
    }
    ensure_chromium_in(&cache_root, log, &|url| {
        reqwest::blocking::get(url)
            .map_err(|e| format!("could not reach {url}: {e}"))?
            .bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("could not reach {url}: {e}"))
    })
}

fn library_package(lib: &str) -> Option<&'static str> {
    let pairs: &[(&str, &str)] = &[
        ("libnss3.so", "libnss3"),
        ("libnssutil3.so", "libnss3"),
        ("libsmime3.so", "libnss3"),
        ("libnspr4.so", "libnspr4"),
        ("libplc4.so", "libnspr4"),
        ("libplds4.so", "libnspr4"),
        ("libatk-1.0.so", "libatk1.0-0"),
        ("libatk-bridge-2.0.so", "libatk-bridge2.0-0"),
        ("libatspi.so", "libatspi2.0-0"),
        ("libatomic.so", "libatomic1"),
        ("libavahi-client.so", "libavahi-client3"),
        ("libavahi-common.so", "libavahi-common3"),
        ("libblkid.so", "libblkid1"),
        ("libbrotlicommon.so", "libbrotli1"),
        ("libbrotlidec.so", "libbrotli1"),
        ("libbz2.so", "libbz2-1.0"),
        ("libcairo.so", "libcairo2"),
        ("libcom_err.so", "libcom-err2"),
        ("libcups.so", "libcups2"),
        ("libdatrie.so", "libdatrie1"),
        ("libdbus-1.so", "libdbus-1-3"),
        ("libdrm.so", "libdrm2"),
        ("libexpat.so", "libexpat1"),
        ("libffi.so", "libffi8"),
        ("libfontconfig.so", "libfontconfig1"),
        ("libfreetype.so", "libfreetype6"),
        ("libfribidi.so", "libfribidi0"),
        ("libgbm.so", "libgbm1"),
        ("libgio-2.0.so", "libglib2.0-0"),
        ("libglib-2.0.so", "libglib2.0-0"),
        ("libgmodule-2.0.so", "libglib2.0-0"),
        ("libgobject-2.0.so", "libglib2.0-0"),
        ("libgmp.so", "libgmp10"),
        ("libgnutls.so", "libgnutls30"),
        ("libgraphite2.so", "libgraphite2-3"),
        ("libgssapi_krb5.so", "libgssapi-krb5-2"),
        ("libharfbuzz.so", "libharfbuzz0b"),
        ("libhogweed.so", "libhogweed6"),
        ("libidn2.so", "libidn2-0"),
        ("libk5crypto.so", "libk5crypto3"),
        ("libkeyutils.so", "libkeyutils1"),
        ("libkrb5.so", "libkrb5-3"),
        ("libkrb5support.so", "libkrb5support0"),
        ("libmount.so", "libmount1"),
        ("libnettle.so", "libnettle8"),
        ("libp11-kit.so", "libp11-kit0"),
        ("libpango-1.0.so", "libpango-1.0-0"),
        ("libpcre2-8.so", "libpcre2-8-0"),
        ("libpixman-1.so", "libpixman-1-0"),
        ("libpng16.so", "libpng16-16"),
        ("libselinux.so", "libselinux1"),
        ("libsystemd.so", "libsystemd0"),
        ("libtasn1.so", "libtasn1-6"),
        ("libthai.so", "libthai0"),
        ("libudev.so", "libudev1"),
        ("libunistring.so", "libunistring5"),
        ("libX11.so", "libx11-6"),
        ("libXau.so", "libxau6"),
        ("libxcb-render.so", "libxcb-render0"),
        ("libxcb-shm.so", "libxcb-shm0"),
        ("libxcb.so", "libxcb1"),
        ("libXcomposite.so", "libxcomposite1"),
        ("libXdamage.so", "libxdamage1"),
        ("libXdmcp.so", "libxdmcp6"),
        ("libXext.so", "libxext6"),
        ("libXfixes.so", "libxfixes3"),
        ("libXi.so", "libxi6"),
        ("libxkbcommon.so", "libxkbcommon0"),
        ("libXrandr.so", "libxrandr2"),
        ("libXrender.so", "libxrender1"),
        ("libXRes.so", "libxres1"),
        ("libXtst.so", "libxtst6"),
        ("libXss.so", "libxss1"),
        ("libz.so", "zlib1g"),
        ("libasound.so", "libasound2"),
    ];
    pairs
        .iter()
        .find(|(prefix, _)| lib.starts_with(prefix))
        .map(|(_, package)| *package)
}

pub fn missing_libraries_from_ldd(output: &str) -> Vec<String> {
    let mut out = Vec::<String>::new();
    for line in output.lines() {
        if !line.contains("=> not found") {
            continue;
        }
        let lib = line
            .split("=>")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !lib.is_empty() && !out.iter().any(|x| x == lib) {
            out.push(lib.to_string());
        }
    }
    out
}

pub fn missing_libraries_message(output: &str) -> Option<String> {
    let libs = missing_libraries_from_ldd(output);
    if libs.is_empty() {
        return None;
    }
    let mut packages = Vec::<String>::new();
    for lib in &libs {
        if let Some(package) = library_package(lib) {
            let package = if package == "libasound2" {
                "$(if apt-cache show libasound2t64 >/dev/null 2>&1; then echo libasound2t64; else echo libasound2; fi)".to_string()
            } else {
                package.to_string()
            };
            if !packages.iter().any(|x| x == &package) {
                packages.push(package);
            }
        }
    }
    let install = if packages.is_empty() {
        "install the packages that provide them with your system package manager".to_string()
    } else {
        format!("sudo apt-get install -y {}", packages.join(" "))
    };
    Some(format!(
        "Chrome is missing shared libraries: {}\n{install}",
        libs.join(", ")
    ))
}

fn ldd_missing_libraries(chrome: &Path) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let out = Command::new("ldd").arg(chrome).output().ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    missing_libraries_message(&text)
}

fn chrome_start_error(chrome: &Path, base: impl AsRef<str>) -> String {
    let base = base.as_ref();
    if let Some(missing) = ldd_missing_libraries(chrome) {
        format!("{base}\n{missing}")
    } else {
        base.to_string()
    }
}

/// Keeps Chrome off the macOS login keychain: without these it asks for the password of 'Chromium Safe Storage' in a
/// window. Every start of a browser needs them, the tests' own included.
pub const NO_KEYCHAIN: [&str; 2] = ["--use-mock-keychain", "--password-store=basic"];

const CHROME_ARGS: &[&str] = &[
    "--headless=new",
    "--disable-gpu",
    "--disable-checker-imaging",
    "--no-first-run",
    "--no-default-browser-check",
    "--remote-debugging-port=0",
    "--no-sandbox",
    NO_KEYCHAIN[0],
    NO_KEYCHAIN[1],
];

struct CdpBrowser {
    child: Child,
    root: PathBuf,
    ws: WebSocket<TcpStream>,
    next_id: u64,
    browser_context: String,
    network_active: HashMap<String, usize>,
    network_activity: HashMap<String, Instant>,
    document_statuses: HashMap<String, HashMap<String, u16>>,
    document_frame: HashMap<String, String>,
}

fn cdp_error(e: tungstenite::Error) -> String {
    match e {
        tungstenite::Error::Io(io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            "timed out waiting for Chromium".into()
        }
        e => e.to_string(),
    }
}

static PROFILE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ChromePaths {
    root: PathBuf,
    profile: PathBuf,
}

#[cfg(unix)]
const BROWSER_TMP_BASE_MAX_LEN: usize = 32;

#[cfg(unix)]
fn browser_temp_base() -> PathBuf {
    let configured = std::env::temp_dir();
    if configured.is_absolute() && configured.as_os_str().len() <= BROWSER_TMP_BASE_MAX_LEN {
        configured
    } else {
        PathBuf::from("/tmp")
    }
}

#[cfg(not(unix))]
fn browser_temp_base() -> PathBuf {
    std::env::temp_dir()
}

fn new_chrome_paths() -> Result<ChromePaths, String> {
    for _ in 0..100 {
        let serial = PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            browser_temp_base().join(format!("appbook-chrome-{}{serial:03}", std::process::id()));
        #[cfg(unix)]
        let dir = {
            use std::os::unix::fs::DirBuilderExt;
            let mut dir = fs::DirBuilder::new();
            dir.mode(0o700);
            dir
        };
        #[cfg(not(unix))]
        let dir = fs::DirBuilder::new();
        match dir.create(&root) {
            Ok(()) => {
                let profile = root.join("p");
                match dir.create(&profile) {
                    Ok(()) => return Ok(ChromePaths { root, profile }),
                    Err(e) => {
                        let _ = fs::remove_dir_all(&root);
                        return Err(format!("{}: {e}", profile.display()));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", root.display())),
        }
    }
    Err("could not create a unique Chromium profile folder".into())
}

#[cfg(unix)]
fn remove_socket_file(dir: &Path, name: &str) -> bool {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

#[cfg(unix)]
fn remove_linked_socket_folder(root: &Path) {
    use std::os::unix::fs::MetadataExt;

    let link = root.join("p").join("SingletonSocket");
    let Ok(target) = fs::read_link(link) else {
        return;
    };
    if !target.is_absolute() || target.file_name() != Some(std::ffi::OsStr::new("SingletonSocket"))
    {
        return;
    }
    let Some(parent) = target.parent() else {
        return;
    };
    let Ok(root_real) = fs::canonicalize(root) else {
        return;
    };
    let Ok(parent_real) = fs::canonicalize(parent) else {
        return;
    };
    if parent_real.starts_with(root_real) {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(parent) else {
        return;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return;
    }
    if meta.uid() != nix::unistd::geteuid().as_raw() {
        return;
    }
    if !remove_socket_file(&parent_real, "SingletonSocket")
        || !remove_socket_file(&parent_real, "SingletonCookie")
    {
        return;
    }
    let _ = fs::remove_dir(parent_real);
}

#[cfg(not(unix))]
fn remove_linked_socket_folder(_root: &Path) {}

fn remove_chrome_tree(root: &Path) {
    remove_linked_socket_folder(root);
    for _ in 0..20 {
        if fs::remove_dir_all(root).is_ok() || !root.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_chrome(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        #[cfg(unix)]
        {
            let _ = child.try_wait();
            if !browser_group_exists(child.id()) {
                return true;
            }
        }
        #[cfg(not(unix))]
        if matches!(child.try_wait(), Ok(Some(_))) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn signal_browser_group(pid: u32, signal: nix::sys::signal::Signal) {
    let group = nix::unistd::Pid::from_raw(pid as i32);
    let _ = nix::sys::signal::killpg(group, signal);
}

#[cfg(unix)]
fn browser_group_exists(pid: u32) -> bool {
    let group = nix::unistd::Pid::from_raw(pid as i32);
    match nix::sys::signal::killpg(group, None) {
        Ok(()) => true,
        Err(nix::errno::Errno::ESRCH) => false,
        Err(_) => true,
    }
}

#[cfg(unix)]
mod browser_signals {
    use super::{
        browser_group_exists, duration_env_ms, new_chrome_paths, remove_chrome_tree,
        signal_browser_group, ChromePaths,
    };
    use nix::sys::signal::{SigSet, Signal};
    use signal_hook::iterator::Signals;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, Option<u32>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static WATCHED: OnceLock<Vec<Signal>> = OnceLock::new();
    static WATCHER: OnceLock<Result<(), String>> = OnceLock::new();
    static SHUTDOWN_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

    fn lock_active() -> MutexGuard<'static, HashMap<PathBuf, Option<u32>>> {
        ACTIVE.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn signal_set(signals: &[Signal]) -> SigSet {
        let mut set = SigSet::empty();
        for signal in signals {
            set.add(*signal);
        }
        set
    }

    fn ignored_at_start(signal: Signal) -> bool {
        let mut action = std::mem::MaybeUninit::<nix::libc::sigaction>::uninit();
        // SAFETY: the new-action pointer is null, so this is one read-only query of
        // the current disposition into valid writable memory. No handler is installed,
        // changed or invoked; the memory is read only after the call succeeds.
        unsafe {
            nix::libc::sigaction(signal as i32, std::ptr::null(), action.as_mut_ptr()) == 0
                && action.assume_init().sa_sigaction == nix::libc::SIG_IGN
        }
    }

    fn watched_signals() -> &'static [Signal] {
        WATCHED.get_or_init(|| {
            [Signal::SIGHUP, Signal::SIGINT, Signal::SIGTERM]
                .into_iter()
                .filter(|signal| !ignored_at_start(*signal))
                .collect()
        })
    }

    fn install_watcher() -> Result<(), String> {
        match WATCHER.get_or_init(|| {
            let watched = watched_signals();
            if watched.is_empty() {
                return Ok(());
            }
            let numbers: Vec<i32> = watched.iter().map(|signal| *signal as i32).collect();
            let mut signals = match Signals::new(&numbers) {
                Ok(signals) => signals,
                Err(e) => return Err(format!("could not watch browser shutdown signals: {e}")),
            };
            let set = signal_set(watched);
            std::thread::spawn(move || {
                let _ = set.thread_unblock();
                if let Some(signal) = signals.forever().next() {
                    cleanup_and_exit(signal);
                }
            });
            Ok(())
        }) {
            Ok(()) => Ok(()),
            Err(e) => Err(e.clone()),
        }
    }

    pub struct SignalMask {
        previous: SigSet,
    }

    impl SignalMask {
        pub fn enter() -> Result<Self, String> {
            let all = signal_set(&[Signal::SIGHUP, Signal::SIGINT, Signal::SIGTERM]);
            let previous = SigSet::thread_get_mask()
                .map_err(|e| format!("could not read the browser shutdown signal mask: {e}"))?;
            if let Err(e) = all.thread_block() {
                return Err(format!("could not mask browser shutdown signals: {e}"));
            }
            if let Err(e) = install_watcher() {
                let _ = previous.thread_set_mask();
                return Err(e);
            }
            Ok(Self { previous })
        }
    }

    impl Drop for SignalMask {
        fn drop(&mut self) {
            let _ = self.previous.thread_set_mask();
        }
    }

    struct SpawnSignalMask {
        previous: SigSet,
    }

    impl SpawnSignalMask {
        fn enter() -> Result<Self, String> {
            let previous = SigSet::thread_get_mask()
                .map_err(|e| format!("could not read the browser spawn signal mask: {e}"))?;
            SigSet::empty()
                .thread_set_mask()
                .map_err(|e| format!("could not clear the browser spawn signal mask: {e}"))?;
            Ok(Self { previous })
        }
    }

    impl Drop for SpawnSignalMask {
        fn drop(&mut self) {
            let _ = self.previous.thread_set_mask();
        }
    }

    pub fn spawn_registered(
        chrome: &Path,
        configure: impl FnOnce(&mut Command, &ChromePaths),
    ) -> Result<(Child, ChromePaths), String> {
        let mut active = lock_active();
        let paths = new_chrome_paths()?;
        active.insert(paths.root.clone(), None);
        let mut command = Command::new(chrome);
        configure(&mut command, &paths);
        let spawned = match SpawnSignalMask::enter() {
            Ok(_empty) => command
                .spawn()
                .map_err(|e| format!("{}: {e}", chrome.display())),
            Err(e) => Err(e),
        };
        match spawned {
            Ok(child) => {
                active.insert(paths.root.clone(), Some(child.id()));
                drop(active);
                Ok((child, paths))
            }
            Err(e) => {
                active.remove(&paths.root);
                remove_chrome_tree(&paths.root);
                Err(e)
            }
        }
    }

    pub fn shutdown_in_progress() -> bool {
        SHUTDOWN_IN_PROGRESS.load(Ordering::Acquire)
    }

    pub fn deregister(root: &Path) {
        lock_active().remove(root);
    }

    fn wait_for_group_exit(pid: u32, timeout: Duration) -> bool {
        let child = nix::unistd::Pid::from_raw(pid as i32);
        let deadline = Instant::now() + timeout;
        loop {
            let _ = nix::sys::wait::waitpid(child, Some(nix::sys::wait::WaitPidFlag::WNOHANG));
            if !browser_group_exists(pid) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn terminate_group(pid: u32) {
        signal_browser_group(pid, Signal::SIGTERM);
        let wait = duration_env_ms("APPBOOK_BROWSER_STOP_TIMEOUT_MS", 3_000);
        if !wait_for_group_exit(pid, wait) {
            signal_browser_group(pid, Signal::SIGKILL);
            let _ = wait_for_group_exit(pid, Duration::from_millis(100));
        }
    }

    fn cleanup_and_exit(signal: i32) -> ! {
        SHUTDOWN_IN_PROGRESS.store(true, Ordering::Release);
        let active = lock_active();
        for (root, pid) in active.iter() {
            if let Some(pid) = pid {
                terminate_group(*pid);
            }
            remove_chrome_tree(root);
        }
        std::process::exit(128 + signal);
    }
}

#[cfg(not(unix))]
mod browser_signals {
    use super::{new_chrome_paths, remove_chrome_tree, ChromePaths};
    use std::path::Path;
    use std::process::{Child, Command};

    pub struct SignalMask;

    impl SignalMask {
        pub fn enter() -> Result<Self, String> {
            Ok(Self)
        }
    }

    pub fn spawn_registered(
        chrome: &Path,
        configure: impl FnOnce(&mut Command, &ChromePaths),
    ) -> Result<(Child, ChromePaths), String> {
        let paths = new_chrome_paths()?;
        let mut command = Command::new(chrome);
        configure(&mut command, &paths);
        match command.spawn() {
            Ok(child) => Ok((child, paths)),
            Err(e) => {
                remove_chrome_tree(&paths.root);
                Err(format!("{}: {e}", chrome.display()))
            }
        }
    }

    pub fn shutdown_in_progress() -> bool {
        false
    }

    pub fn deregister(_root: &Path) {}
}

/// During signal shutdown the watcher stops the browser group, removes the temp
/// trees and exits 128+signal. Without this funnel the main thread's own exit
/// could win the race and cut the cleanup short.
fn park_if_browser_shutdown() {
    while browser_signals::shutdown_in_progress() {
        std::thread::park();
    }
}

fn capture_attempt(capture: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let result = capture();
    if result.is_err() {
        park_if_browser_shutdown();
    }
    result
}

fn finish_chrome_stop(root: &Path) {
    remove_chrome_tree(root);
    browser_signals::deregister(root);
}

fn terminate_chrome(child: &mut Child, root: &Path, term_wait: Duration) {
    #[cfg(unix)]
    signal_browser_group(child.id(), nix::sys::signal::Signal::SIGTERM);
    if !wait_for_chrome(child, term_wait) {
        #[cfg(unix)]
        signal_browser_group(child.id(), nix::sys::signal::Signal::SIGKILL);
        let _ = child.kill();
        let _ = child.wait();
    }
    finish_chrome_stop(root);
}

fn stop_chrome(child: &mut Child, root: &Path) {
    let wait = duration_env_ms("APPBOOK_BROWSER_STOP_TIMEOUT_MS", 3_000);
    terminate_chrome(child, root, wait);
}

fn stop_chrome_after_close(child: &mut Child, root: &Path) {
    let close_wait = duration_env_ms("APPBOOK_BROWSER_STOP_TIMEOUT_MS", 3_000);
    if wait_for_chrome(child, close_wait) {
        finish_chrome_stop(root);
    } else {
        let term_wait = duration_env_ms("APPBOOK_BROWSER_TERM_TIMEOUT_MS", 1_000);
        terminate_chrome(child, root, term_wait);
    }
}

enum BrowserStderr {
    Line(String),
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BrowserStartPhase {
    Spawned,
    Listening,
    CdpFound,
    Connected,
}

enum BrowserStart {
    Spawned {
        attempt: u64,
        child: Child,
        root: PathBuf,
    },
    Listening {
        attempt: u64,
        child: Child,
        root: PathBuf,
        lines: Receiver<BrowserStderr>,
    },
    CdpFound {
        attempt: u64,
        child: Child,
        root: PathBuf,
        lines: Receiver<BrowserStderr>,
        wsurl: String,
    },
    Connected {
        child: Child,
        root: PathBuf,
        ws: Box<WebSocket<TcpStream>>,
    },
}

impl BrowserStart {
    fn phase(&self) -> BrowserStartPhase {
        match self {
            Self::Spawned { .. } => BrowserStartPhase::Spawned,
            Self::Listening { .. } => BrowserStartPhase::Listening,
            Self::CdpFound { .. } => BrowserStartPhase::CdpFound,
            Self::Connected { .. } => BrowserStartPhase::Connected,
        }
    }

    fn into_child_root(self) -> (Child, PathBuf) {
        match self {
            Self::Spawned { child, root, .. }
            | Self::Listening { child, root, .. }
            | Self::CdpFound { child, root, .. } => (child, root),
            Self::Connected { child, root, .. } => (child, root),
        }
    }
}

const BROWSER_START_TRANSITIONS: &[(BrowserStartPhase, BrowserStartPhase)] = &[
    (BrowserStartPhase::Spawned, BrowserStartPhase::Listening),
    (BrowserStartPhase::Listening, BrowserStartPhase::CdpFound),
    (BrowserStartPhase::CdpFound, BrowserStartPhase::Connected),
];

enum BrowserStartEvent {
    StderrOpened {
        attempt: u64,
        lines: Receiver<BrowserStderr>,
    },
    CdpUrl {
        attempt: u64,
        wsurl: String,
    },
    Connected {
        attempt: u64,
        ws: Box<WebSocket<TcpStream>>,
    },
}

impl BrowserStartEvent {
    fn phase(&self) -> BrowserStartPhase {
        match self {
            Self::StderrOpened { .. } => BrowserStartPhase::Listening,
            Self::CdpUrl { .. } => BrowserStartPhase::CdpFound,
            Self::Connected { .. } => BrowserStartPhase::Connected,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BrowserStartMoveError {
    Unlisted,
    Late,
}

struct BrowserStartRefusal {
    state: BrowserStart,
    error: BrowserStartMoveError,
}

fn move_browser_start(
    from: BrowserStart,
    event: BrowserStartEvent,
) -> Result<BrowserStart, Box<BrowserStartRefusal>> {
    let pair = (from.phase(), event.phase());
    if !BROWSER_START_TRANSITIONS.contains(&pair) {
        return Err(Box::new(BrowserStartRefusal {
            state: from,
            error: BrowserStartMoveError::Unlisted,
        }));
    }
    match (from, event) {
        (
            BrowserStart::Spawned {
                attempt,
                child,
                root,
            },
            BrowserStartEvent::StderrOpened {
                attempt: event_attempt,
                lines,
            },
        ) => {
            if event_attempt != attempt {
                Err(Box::new(BrowserStartRefusal {
                    state: BrowserStart::Spawned {
                        attempt,
                        child,
                        root,
                    },
                    error: BrowserStartMoveError::Late,
                }))
            } else {
                Ok(BrowserStart::Listening {
                    attempt,
                    child,
                    root,
                    lines,
                })
            }
        }
        (
            BrowserStart::Listening {
                attempt,
                child,
                root,
                lines,
            },
            BrowserStartEvent::CdpUrl {
                attempt: event_attempt,
                wsurl,
            },
        ) => {
            if event_attempt != attempt {
                Err(Box::new(BrowserStartRefusal {
                    state: BrowserStart::Listening {
                        attempt,
                        child,
                        root,
                        lines,
                    },
                    error: BrowserStartMoveError::Late,
                }))
            } else {
                Ok(BrowserStart::CdpFound {
                    attempt,
                    child,
                    root,
                    lines,
                    wsurl,
                })
            }
        }
        (
            BrowserStart::CdpFound {
                attempt,
                child,
                root,
                lines,
                wsurl,
            },
            BrowserStartEvent::Connected {
                attempt: event_attempt,
                ws,
            },
        ) => {
            if event_attempt != attempt {
                Err(Box::new(BrowserStartRefusal {
                    state: BrowserStart::CdpFound {
                        attempt,
                        child,
                        root,
                        lines,
                        wsurl,
                    },
                    error: BrowserStartMoveError::Late,
                }))
            } else {
                Ok(BrowserStart::Connected { child, root, ws })
            }
        }
        (state, _) => Err(Box::new(BrowserStartRefusal {
            state,
            error: BrowserStartMoveError::Unlisted,
        })),
    }
}

fn fail_browser_start(state: BrowserStart, message: String) -> String {
    let (mut child, root) = state.into_child_root();
    stop_chrome(&mut child, &root);
    message
}

fn transition_browser_start(
    state: BrowserStart,
    event: BrowserStartEvent,
) -> Result<BrowserStart, String> {
    move_browser_start(state, event).map_err(|refusal| {
        let refusal = *refusal;
        let detail = match refusal.error {
            BrowserStartMoveError::Unlisted => "unlisted Chromium start transition",
            BrowserStartMoveError::Late => "late Chromium start event",
        };
        fail_browser_start(refusal.state, detail.into())
    })
}

fn connect_cdp_ws(wsurl: &str, deadline: Instant) -> Result<WebSocket<TcpStream>, String> {
    let parsed = url::Url::parse(wsurl).map_err(|e| format!("{wsurl}: {e}"))?;
    if parsed.scheme() != "ws" {
        return Err(format!("{wsurl}: only ws:// CDP sockets are supported"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("{wsurl}: missing host"))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| format!("{wsurl}: missing port"))?;
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("{wsurl}: {e}"))?;
    let mut last_error = None;
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(format!("{wsurl}: timed out waiting for Chromium CDP"));
                }
                stream
                    .set_nodelay(true)
                    .map_err(|e| format!("{wsurl}: {e}"))?;
                stream
                    .set_read_timeout(Some(remaining))
                    .map_err(|e| format!("{wsurl}: {e}"))?;
                stream
                    .set_write_timeout(Some(remaining))
                    .map_err(|e| format!("{wsurl}: {e}"))?;
                return client(wsurl, stream)
                    .map(|(ws, _)| ws)
                    .map_err(|e| format!("{wsurl}: {e}"));
            }
            Err(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(e) => Err(format!("{wsurl}: {e}")),
        None => Err(format!("{wsurl}: no address resolved")),
    }
}

impl CdpBrowser {
    fn launch(log: &mut dyn FnMut(&str)) -> Result<Self, String> {
        let chrome = ensure_chromium(log)?;
        let (mut child, ChromePaths { root, profile: _ }) =
            browser_signals::spawn_registered(&chrome, |command, paths| {
                command
                    .args(CHROME_ARGS)
                    .arg(format!("--user-data-dir={}", paths.profile.display()))
                    .arg("about:blank")
                    .env("TMPDIR", &paths.root)
                    .stdin(Stdio::null())
                    .stderr(Stdio::piped())
                    .stdout(Stdio::null());
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    command.process_group(0);
                }
            })
            .map_err(|e| chrome_start_error(&chrome, e))?;
        let Some(stderr) = child.stderr.take() else {
            stop_chrome(&mut child, &root);
            return Err("Chromium stderr was not piped".into());
        };
        let (stderr_tx, stderr_rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = stderr_tx.send(BrowserStderr::Closed);
                        break;
                    }
                    Ok(_) => {
                        if stderr_tx.send(BrowserStderr::Line(line)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = stderr_tx.send(BrowserStderr::Closed);
                        break;
                    }
                }
            }
        });

        static START_ATTEMPT: AtomicU64 = AtomicU64::new(0);
        let attempt = START_ATTEMPT.fetch_add(1, Ordering::Relaxed) + 1;
        let mut state = BrowserStart::Spawned {
            attempt,
            child,
            root,
        };
        state = transition_browser_start(
            state,
            BrowserStartEvent::StderrOpened {
                attempt,
                lines: stderr_rx,
            },
        )?;
        let start_timeout = duration_env_ms("APPBOOK_BROWSER_START_TIMEOUT_MS", 10_000);
        let deadline = Instant::now() + start_timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(fail_browser_start(
                    state,
                    chrome_start_error(&chrome, "timed out waiting for Chromium CDP"),
                ));
            }
            let wait = deadline.saturating_duration_since(now);
            let received = match &state {
                BrowserStart::Listening { lines, .. } => lines.recv_timeout(wait),
                _ => Err(RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(BrowserStderr::Line(line)) => {
                    if let Some(at) = line.find("DevTools listening on ") {
                        let wsurl = line[at + "DevTools listening on ".len()..]
                            .trim()
                            .to_string();
                        state = transition_browser_start(
                            state,
                            BrowserStartEvent::CdpUrl { attempt, wsurl },
                        )?;
                        break;
                    }
                }
                Ok(BrowserStderr::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(fail_browser_start(
                        state,
                        chrome_start_error(&chrome, "Chromium exited before exposing CDP"),
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(fail_browser_start(
                        state,
                        chrome_start_error(&chrome, "timed out waiting for Chromium CDP"),
                    ));
                }
            }
        }

        let wsurl = match &state {
            BrowserStart::CdpFound { wsurl, .. } => wsurl.clone(),
            _ => {
                return Err(fail_browser_start(
                    state,
                    "unlisted Chromium start transition".into(),
                ));
            }
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(fail_browser_start(
                state,
                chrome_start_error(&chrome, "timed out waiting for Chromium CDP"),
            ));
        }
        let mut ws = match connect_cdp_ws(&wsurl, deadline) {
            Ok(ws) => ws,
            Err(e) => return Err(fail_browser_start(state, e)),
        };
        // A page must never hang the whole run: treat half a minute without a CDP reply as that capture's failure.
        let cdp_timeout = duration_env_ms("APPBOOK_CDP_TIMEOUT_MS", 30_000);
        let _ = ws.get_mut().set_read_timeout(Some(cdp_timeout));
        let _ = ws.get_mut().set_write_timeout(Some(cdp_timeout));
        state = transition_browser_start(
            state,
            BrowserStartEvent::Connected {
                attempt,
                ws: Box::new(ws),
            },
        )?;
        let (child, root, ws) = match state {
            BrowserStart::Connected { child, root, ws } => (child, root, *ws),
            other => {
                return Err(fail_browser_start(
                    other,
                    "unlisted Chromium start transition".into(),
                ));
            }
        };
        let mut browser = Self {
            child,
            root,
            ws,
            next_id: 0,
            browser_context: String::new(),
            network_active: HashMap::new(),
            network_activity: HashMap::new(),
            document_statuses: HashMap::new(),
            document_frame: HashMap::new(),
        };
        browser.browser_context = browser
            .send(
                "Target.createBrowserContext",
                json!({"disposeOnDetach":true}),
                None,
            )
            .ok()
            .and_then(|r| {
                r.get("browserContextId")
                    .and_then(|x| x.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        Ok(browser)
    }

    fn post(&mut self, method: &str, params: serde_json::Value, session: Option<&str>) {
        self.next_id += 1;
        let mut msg = json!({ "id": self.next_id, "method": method, "params": params });
        if let Some(session) = session {
            msg["sessionId"] = json!(session);
        }
        let _ = self.ws.send(Message::Text(msg.to_string().into()));
    }

    fn send(
        &mut self,
        method: &str,
        params: serde_json::Value,
        session: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            msg["sessionId"] = json!(session);
        }
        self.ws
            .send(Message::Text(msg.to_string().into()))
            .map_err(cdp_error)?;
        loop {
            let read = self.ws.read().map_err(cdp_error)?;
            if let Message::Text(text) = read {
                let v: serde_json::Value =
                    serde_json::from_str(&text).map_err(|e| e.to_string())?;
                if let (Some(method), Some(session)) = (
                    v.get("method").and_then(|x| x.as_str()),
                    v.get("sessionId").and_then(|x| x.as_str()),
                ) {
                    if method == "Network.requestWillBeSent" {
                        *self.network_active.entry(session.to_string()).or_insert(0) += 1;
                        self.network_activity
                            .insert(session.to_string(), Instant::now());
                    } else if method == "Network.responseReceived" {
                        let is_document = v
                            .get("params")
                            .and_then(|p| p.get("type"))
                            .and_then(|x| x.as_str())
                            == Some("Document");
                        if is_document {
                            if let (Some(frame), Some(status)) = (
                                v.get("params")
                                    .and_then(|p| p.get("frameId"))
                                    .and_then(|x| x.as_str()),
                                v.get("params")
                                    .and_then(|p| p.get("response"))
                                    .and_then(|r| r.get("status"))
                                    .and_then(|x| x.as_u64())
                                    .map(|x| x as u16),
                            ) {
                                self.document_statuses
                                    .entry(session.to_string())
                                    .or_default()
                                    .insert(frame.to_string(), status);
                            }
                        }
                    } else if method == "Network.loadingFinished"
                        || method == "Network.loadingFailed"
                    {
                        let n = self.network_active.entry(session.to_string()).or_insert(0);
                        *n = n.saturating_sub(1);
                        self.network_activity
                            .insert(session.to_string(), Instant::now());
                    }
                }
                if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                    if let Some(err) = v.get("error") {
                        return Err(format!(
                            "{method}: {}",
                            err.get("message")
                                .and_then(|x| x.as_str())
                                .unwrap_or("CDP error")
                        ));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(json!({})));
                }
            }
        }
    }

    fn close_target(&mut self, target: &str) {
        let _ = self.send("Target.closeTarget", json!({"targetId": target}), None);
    }

    fn main_document_status(&self, session: &str) -> Option<u16> {
        let frame = self.document_frame.get(session)?;
        self.document_statuses.get(session)?.get(frame).copied()
    }
}

impl Drop for CdpBrowser {
    fn drop(&mut self) {
        self.post("Browser.close", json!({}), None);
        stop_chrome_after_close(&mut self.child, &self.root);
    }
}

struct PageSession {
    target: String,
    session: String,
    load_timed_out: bool,
}

fn open_page(
    browser: &mut CdpBrowser,
    url: &str,
    w: u32,
    h: u32,
    scale: u32,
) -> Result<PageSession, String> {
    let target = browser
        .send(
            "Target.createTarget",
            if browser.browser_context.is_empty() {
                json!({"url":"about:blank"})
            } else {
                json!({"url":"about:blank","browserContextId":browser.browser_context})
            },
            None,
        )?
        .get("targetId")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let session = browser
        .send(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
            None,
        )?
        .get("sessionId")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let p = PageSession {
        target,
        session,
        load_timed_out: false,
    };
    browser.send("Page.enable", json!({}), Some(&p.session))?;
    browser.send("Runtime.enable", json!({}), Some(&p.session))?;
    browser.send("Network.enable", json!({}), Some(&p.session))?;
    browser
        .network_activity
        .insert(p.session.clone(), Instant::now());
    browser
        .document_statuses
        .insert(p.session.clone(), HashMap::new());
    browser.send(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":w,"height":h,"deviceScaleFactor":scale,"mobile":false}),
        Some(&p.session),
    )?;
    browser.send(
        "Emulation.setEmulatedMedia",
        json!({"features":[{"name":"prefers-reduced-motion","value":"reduce"}]}),
        Some(&p.session),
    )?;
    let nav = match browser.send("Page.navigate", json!({"url":url}), Some(&p.session)) {
        Ok(nav) => nav,
        Err(e) => {
            browser.close_target(&p.target);
            return Err(e);
        }
    };
    if let Some(error) = nav.get("errorText").and_then(|x| x.as_str()) {
        browser.close_target(&p.target);
        return Err(format!("page could not be reached: {error}"));
    }
    if let Some(frame) = nav.get("frameId").and_then(|x| x.as_str()) {
        browser
            .document_frame
            .insert(p.session.clone(), frame.to_string());
    }
    let deadline = Instant::now() + duration_env_ms("APPBOOK_LOAD_TIMEOUT_MS", LOAD_TIMEOUT_MS);
    let mut p = p;
    loop {
        let state = browser
            .send(
                "Runtime.evaluate",
                json!({"expression":"(document.readyState || \"\") + \"\\n\" + (location.href || \"\")","returnByValue":true}),
                Some(&p.session),
            )
            .ok()
            .and_then(|r| {
                r.get("result")
                    .and_then(|x| x.get("value"))
                    .and_then(|x| x.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        let mut lines = state.lines();
        let ready = lines.next().unwrap_or_default();
        let href = lines.next().unwrap_or_default();
        if (ready == "complete" || ready == "interactive") && href != "about:blank" {
            break;
        }
        if Instant::now() > deadline {
            p.load_timed_out = true;
            let _ = browser.send("Page.stopLoading", json!({}), Some(&p.session));
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    if !p.load_timed_out {
        let _ = browser.send(
            "Runtime.evaluate",
            json!({"expression":"Promise.race([document.fonts ? document.fonts.ready.then(()=>true) : Promise.resolve(true), new Promise(resolve => setTimeout(() => resolve(false), 1500))])","awaitPromise":true,"returnByValue":true}),
            Some(&p.session),
        );
    }
    Ok(p)
}

fn network_idle(browser: &mut CdpBrowser, session: &str) -> bool {
    let start = Instant::now();
    let timeout = duration_env_ms("APPBOOK_NETWORK_IDLE_TIMEOUT_MS", 5_000);
    loop {
        let active = browser.network_active.get(session).copied().unwrap_or(0);
        let quiet_for = browser
            .network_activity
            .get(session)
            .map(|x| x.elapsed())
            .unwrap_or_else(|| start.elapsed());
        if active == 0 && quiet_for >= timeout.min(Duration::from_millis(500)) {
            return false;
        }
        if start.elapsed() >= timeout {
            return true;
        }
        let _ = browser.send(
            "Runtime.evaluate",
            json!({"expression":"1","returnByValue":true}),
            Some(session),
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn eval_f64(browser: &mut CdpBrowser, session: &str, expression: &str) -> Result<f64, String> {
    Ok(browser
        .send(
            "Runtime.evaluate",
            json!({"expression":expression,"returnByValue":true}),
            Some(session),
        )?
        .get("result")
        .and_then(|x| x.get("value"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0))
}

fn screenshot(
    browser: &mut CdpBrowser,
    session: &str,
    to: &Path,
    full_page: bool,
    clip: Option<(u32, u32)>,
) -> Result<(), String> {
    let mut params = json!({"format":"jpeg","quality":72,"captureBeyondViewport":full_page});
    if let Some((width, height)) = clip {
        params["clip"] = json!({"x":0,"y":0,"width":width,"height":height,"scale":1});
    }
    let data = browser
        .send("Page.captureScreenshot", params, Some(session))?
        .get("data")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    if data.is_empty() {
        return Err("screenshot returned no image data".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        return Err("screenshot returned empty image data".into());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = to.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, to).map_err(|e| e.to_string())?;
    match fs::metadata(to) {
        Ok(meta) if meta.len() > 0 => Ok(()),
        Ok(_) => Err("screenshot wrote an empty jpg".into()),
        Err(e) => Err(format!("screenshot did not write {}: {e}", to.display())),
    }
}

fn capture_board(browser: &mut CdpBrowser, b: &Board, out: &Path) -> Result<(), String> {
    let url = url::Url::from_file_path(&b.file)
        .map_err(|_| format!("bad file URL {}", b.file.display()))?
        .to_string();
    let p = open_page(browser, &url, b.w, b.h, if b.w < 500 { 2 } else { 1 })?;
    let result = screenshot(browser, &p.session, &out.join(&b.shot), false, None);
    browser.close_target(&p.target);
    result
}

fn percent_decode_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            out.push(hex(bytes[i + 1])? * 16 + hex(bytes[i + 2])?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn url_path_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn canonical_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = fs::canonicalize(root).ok()?;
    let path = fs::canonicalize(path).ok()?;
    path.starts_with(root).then_some(path)
}

fn resolve_site_file(root: &Path, request_path: &str) -> Option<PathBuf> {
    let raw = request_path
        .split(['?', '#'])
        .next()
        .unwrap_or(request_path);
    let decoded = percent_decode_path(raw)?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return None;
    }
    let mut candidate = root.to_path_buf();
    for part in decoded.trim_start_matches('/').split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        candidate.push(part);
    }
    if candidate.is_dir() {
        let index = candidate.join("index.html");
        if let Some(file) = canonical_inside(root, &index).filter(|x| x.is_file()) {
            return Some(file);
        }
    }
    if candidate.is_file() {
        return canonical_inside(root, &candidate).filter(|x| x.is_file());
    }
    let mut appended = candidate.as_os_str().to_os_string();
    appended.push(".html");
    let html = PathBuf::from(appended);
    if html.is_file() {
        return canonical_inside(root, &html).filter(|x| x.is_file());
    }
    None
}

fn site_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|x| x.to_str())
        .map(|x| x.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn serve_site_connection(mut stream: TcpStream, root: &Path) {
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|x| x == b"\r\n\r\n") {
                    break;
                }
                if buf.len() > 65536 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let Some(line) = head.lines().next() else {
        return;
    };
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    if !matches!(method, "GET" | "HEAD") {
        let body = b"method not allowed";
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 405 Method Not Allowed\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        );
        if method != "HEAD" {
            let _ = stream.write_all(body);
        }
        return;
    }
    let resolved = resolve_site_file(root, path);
    let (status, content_type, body) =
        match resolved.and_then(|file| fs::read(&file).ok().map(|body| (file, body))) {
            Some((file, body)) => (200u16, site_content_type(&file), body),
            None => (404u16, "text/plain; charset=utf-8", b"not found".to_vec()),
        };
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .as_bytes(),
    );
    if method == "GET" {
        let _ = stream.write_all(&body);
    }
}

struct SiteServer {
    addr: std::net::SocketAddr,
    shutdown: std::sync::Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SiteServer {
    fn start(root: &Path) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let root = root.to_path_buf();
        let shutdown = std::sync::Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let root = root.clone();
                        std::thread::spawn(move || serve_site_connection(stream, &root));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Ok(Self {
            addr,
            shutdown,
            thread: Some(thread),
        })
    }

    fn page_url(&self, rel: &str) -> String {
        format!("http://{}/{}", self.addr, url_path_encode(rel))
    }
}

impl Drop for SiteServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Debug)]
pub struct LandingCapture {
    pub w: u32,
    pub h: u32,
    pub url: String,
    pub page: String,
    pub shot: PathBuf,
    pub competitor: Option<String>,
    pub site_rel: Option<String>,
    pub strict_input_ms: Option<u128>,
}

pub fn landing_page_name(raw: &str) -> String {
    crate::detect::page_name(raw)
}

fn captures_for(url: &str, _out: &Path, base: PathBuf) -> Vec<LandingCapture> {
    [(390, 844), (1280, 800)]
        .into_iter()
        .map(|(w, h)| LandingCapture {
            w,
            h,
            url: url.into(),
            page: landing_page_name(url),
            shot: base.join(format!("{}-{w}.jpg", landing_page_name(url))),
            competitor: None,
            site_rel: None,
            strict_input_ms: None,
        })
        .collect()
}

pub fn landing_captures(landing: &serde_norway::Mapping, out: &Path) -> Vec<LandingCapture> {
    let mut urls = Vec::<String>::new();
    for u in string_list(landing.get(crate::spec::yaml_key("url"))) {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    urls.into_iter()
        .flat_map(|u| captures_for(&u, out, out.join("shots").join("landing")))
        .collect()
}

fn site_captures(inventory: &SiteInventory, out: &Path) -> Vec<LandingCapture> {
    let mut captures = Vec::new();
    for page in &inventory.pages {
        for (w, h) in [(390, 844), (1280, 800)] {
            captures.push(LandingCapture {
                w,
                h,
                url: String::new(),
                page: page.rel.clone(),
                shot: site_shot_path(out, &page.rel, w),
                competitor: None,
                site_rel: Some(page.rel.clone()),
                strict_input_ms: Some(page.input_ms),
            });
        }
    }
    captures
}

pub fn reference_captures(s: &Spec, out: &Path) -> Vec<LandingCapture> {
    if matches!(
        get(s, "parts.reference"),
        Some(serde_norway::Value::Bool(false))
    ) {
        return vec![];
    }
    let mut outv = Vec::new();
    for c in get(s, "competitors")
        .and_then(serde_norway::Value::as_sequence)
        .cloned()
        .unwrap_or_default()
    {
        let name = crate::spec::opt_string(get(&c, "name")).unwrap_or_default();
        let mut urls = Vec::<String>::new();
        for u in string_list(get(&c, "url"))
            .into_iter()
            .filter(|u| http_url(u))
        {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
        for u in urls {
            for mut x in captures_for(
                &u,
                out,
                out.join("shots")
                    .join("reference")
                    .join(if slug(&name).is_empty() {
                        "competitor".into()
                    } else {
                        slug(&name)
                    }),
            ) {
                x.competitor = Some(name.clone());
                outv.push(x);
            }
        }
    }
    outv
}

fn dedup_errors(errs: Vec<String>) -> Vec<String> {
    let mut out = Vec::<String>::new();
    for err in errs {
        if !out.iter().any(|x| x == &err) {
            out.push(err);
        }
    }
    out
}

fn short_capture_reason(errs: &[String]) -> String {
    let joined = dedup_errors(errs.to_vec()).join("; ");
    if let Some(at) = joined.find("HTTP ") {
        let digits: String = joined[at + 5..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            return digits;
        }
    }
    if joined.contains("timed out") {
        return "timed out".into();
    }
    if let Some(at) = joined.find("page could not be reached: ") {
        let rest = joined[at + "page could not be reached: ".len()..].trim();
        let first = rest.split(';').next().unwrap_or(rest).trim();
        if !first.is_empty() {
            return first.chars().take(60).collect();
        }
    }
    let first = joined.lines().next().unwrap_or("capture failed").trim();
    if first.is_empty() {
        "capture failed".into()
    } else {
        first.chars().take(60).collect()
    }
}

fn capture_error(load_timed_out: bool, err: String) -> String {
    if load_timed_out {
        format!("timed out waiting for the page to finish loading; {err}")
    } else {
        err
    }
}

fn capture_landing(
    browser: &mut CdpBrowser,
    x: &LandingCapture,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let mut scale = if x.w < 500 { 2 } else { 1 };
    for _ in 0..2 {
        let p = open_page(browser, &x.url, x.w, x.h, scale)?;
        // networkidle is intentionally bounded: long-poll pages must not hang a capture.
        let mut stopped_early = p.load_timed_out;
        if !p.load_timed_out && network_idle(browser, &p.session) {
            let _ = browser.send("Page.stopLoading", json!({}), Some(&p.session));
            stopped_early = true;
        }
        match browser.main_document_status(&p.session) {
            None => {
                let err = capture_error(
                    stopped_early,
                    "page could not be reached: no response".into(),
                );
                browser.close_target(&p.target);
                return Err(err);
            }
            Some(status) if !(200..300).contains(&status) => {
                let err = capture_error(
                    stopped_early,
                    format!("page could not be reached: HTTP {status}"),
                );
                browser.close_target(&p.target);
                return Err(err);
            }
            _ => {}
        }
        let height = match eval_f64(
            browser,
            &p.session,
            "Math.ceil(Math.max(document.documentElement.scrollHeight,document.documentElement.offsetHeight,document.body?document.body.scrollHeight:0,document.body?document.body.offsetHeight:0))",
        ) {
            Ok(height) if height > 0.0 => height as u32,
            Ok(_) => {
                let err = capture_error(stopped_early, "page height is zero".into());
                browser.close_target(&p.target);
                return Err(err);
            }
            Err(e) => {
                let err = capture_error(
                    stopped_early,
                    format!("could not measure page height: {e}"),
                );
                browser.close_target(&p.target);
                return Err(err);
            }
        };
        if height * scale > MAX_DEVICE_HEIGHT && scale > 1 {
            browser.close_target(&p.target);
            scale = 1;
            continue;
        }
        let cut = height * scale > MAX_DEVICE_HEIGHT;
        let full_height = height.max(x.h);
        let clip = Some((
            x.w,
            if cut {
                MAX_DEVICE_HEIGHT / scale
            } else {
                full_height
            },
        ));
        let result = screenshot(browser, &p.session, &x.shot, true, clip);
        let timed_out = stopped_early;
        browser.close_target(&p.target);
        if cut {
            log(&format!("{}: page is taller than {MAX_DEVICE_HEIGHT} device px; capture cut at {MAX_DEVICE_HEIGHT} px", x.url));
        }
        return result.map_err(|e| capture_error(timed_out, e));
    }
    Err("capture failed".into())
}

fn nonempty_file(path: &Path) -> bool {
    path.metadata().map(|m| m.len() > 0).unwrap_or(false)
}

pub fn thumbs(s: &Spec, dir: &Path, log: &mut dyn FnMut(&str), http: &dyn HttpGet) -> Vec<String> {
    let failed = thumbs_inner(s, dir, log, http);
    park_if_browser_shutdown();
    failed
}

fn thumbs_inner(
    s: &Spec,
    dir: &Path,
    log: &mut dyn FnMut(&str),
    http: &dyn HttpGet,
) -> Vec<String> {
    let out = book_dir(dir);
    let all = boards(s, dir);
    let todo: Vec<_> = all.iter().filter(|b| stale(b, &out)).cloned().collect();
    let mut site_inventory = SiteInventory::default();
    let wanted = {
        let mut v = vec![];
        if let Some(serde_norway::Value::Mapping(landing)) = get(s, "parts.landing") {
            site_inventory = site_landing_inventory(landing, dir);
            v.extend(landing_captures(landing, &out));
            v.extend(site_captures(&site_inventory, &out));
        }
        v.extend(reference_captures(s, &out));
        v
    };
    let stamp = out.join("shots").join("landing").join(".fullpage-v2");
    let mut pages: Vec<_> = wanted
        .iter()
        .filter(|x| {
            if let Some(input_ms) = x.strict_input_ms {
                let shot_ms = file_mtime_ms(&x.shot);
                shot_ms == 0 || !nonempty_file(&x.shot) || capture_is_older(input_ms, shot_ms, 0)
            } else {
                !stamp.exists() || !nonempty_file(&x.shot)
            }
        })
        .cloned()
        .collect();
    let downloads: Vec<_> = desktop_images(s, dir, Some(&out))
        .into_iter()
        .filter(|x| x.remote.is_some() && !x.file.exists())
        .collect();
    log(&format!(
        "{} of {} captures to render",
        todo.len() + pages.len(),
        all.len() + wanted.len()
    ));
    if !downloads.is_empty() {
        log(&format!(
            "{} desktop image{} to download",
            downloads.len(),
            if downloads.len() == 1 { "" } else { "s" }
        ));
    }
    let mut failed = site_inventory.problems.clone();
    for x in downloads {
        let remote = x.remote.clone().unwrap_or_default();
        match http.get(&remote) {
            Ok(r) if r.ok() => {
                if let Some(parent) = x.file.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = x.file.with_extension("tmp");
                if fs::write(&tmp, r.body).is_ok() {
                    let _ = fs::rename(&tmp, &x.file);
                }
            }
            Ok(r) => log(&format!("desktop image {remote}: HTTP {}", r.status)),
            Err(e) => log(&format!(
                "desktop image {remote}: {}",
                e.replace(char::is_whitespace, " ")
            )),
        }
    }
    if todo.is_empty() && pages.is_empty() {
        return failed;
    }
    let _site_server = if pages.iter().any(|x| x.site_rel.is_some()) {
        match site_inventory.root.as_deref().map(SiteServer::start) {
            Some(Ok(server)) => {
                for x in &mut pages {
                    if let Some(rel) = &x.site_rel {
                        x.url = server.page_url(rel);
                    }
                }
                Some(server)
            }
            Some(Err(e)) => {
                failed.push(format!(
                    "parts.landing.site: loopback server did not start: {e}"
                ));
                pages.retain(|x| x.site_rel.is_none());
                None
            }
            None => None,
        }
    } else {
        None
    };
    if todo.is_empty() && pages.is_empty() {
        return failed;
    }
    let _signal_mask = match browser_signals::SignalMask::enter() {
        Ok(mask) => mask,
        Err(e) => {
            failed.push(e);
            return failed;
        }
    };
    let mut browser = match CdpBrowser::launch(log) {
        Ok(b) => b,
        Err(e) => {
            failed.push(e);
            return failed;
        }
    };
    let mut landing_stamp_failed = false;
    let mut reference_logged = std::collections::HashSet::new();
    for x in &pages {
        let mut errs = Vec::new();
        let mut gave_up = false;
        for _ in 0..3 {
            match capture_attempt(|| capture_landing(&mut browser, x, log)) {
                Ok(()) => break,
                Err(e) => {
                    let retryable = !e.contains("timed out waiting for Chromium")
                        && !e.contains("timed out waiting for the page")
                        && !e.contains("page height is zero");
                    errs.push(e);
                    if errs.len() == 3 || !retryable {
                        gave_up = true;
                        break;
                    }
                }
            }
        }
        if gave_up {
            let err_path = capture_error_path(&x.shot);
            if let Some(parent) = err_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&err_path, short_capture_reason(&errs));
            let target = x
                .site_rel
                .as_ref()
                .map(|rel| format!("parts.landing.site/{rel}"))
                .unwrap_or_else(|| x.url.clone());
            let line = format!(
                "{}{} ({}px): {}",
                x.competitor
                    .as_ref()
                    .map(|c| format!("{c}: "))
                    .unwrap_or_default(),
                target,
                x.w,
                dedup_errors(errs).join(", then ")
            );
            if let Some(comp) = &x.competitor {
                if reference_logged.insert(format!("{comp}\0{}", x.url)) {
                    log(&line);
                }
            } else {
                if x.strict_input_ms.is_none() {
                    landing_stamp_failed = true;
                }
                if !failed.iter().any(|x| x == &line) {
                    failed.push(line);
                }
            }
        } else {
            let _ = fs::remove_file(capture_error_path(&x.shot));
        }
    }
    if !wanted.is_empty() && !landing_stamp_failed {
        park_if_browser_shutdown();
        if let Some(parent) = stamp.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&stamp, "1");
    }
    for b in &todo {
        let mut errs = Vec::new();
        for _ in 0..3 {
            match capture_attempt(|| capture_board(&mut browser, b, &out)) {
                Ok(()) => break,
                Err(e) => errs.push(e),
            }
            if errs.len() == 3 {
                break;
            }
        }
        if errs.len() == 3 {
            failed.push(format!(
                "{}: {}",
                b.file.display(),
                dedup_errors(errs).join(", then ")
            ));
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn exited_child() -> Child {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "exit", "0"]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", "exit 0"]);
            command
        };
        let mut child = command.spawn().unwrap();
        child.wait().unwrap();
        child
    }

    fn test_ws() -> Box<WebSocket<TcpStream>> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _server = listener.accept().unwrap();
        Box::new(WebSocket::from_raw_socket(
            stream,
            tungstenite::protocol::Role::Client,
            None,
        ))
    }

    fn browser_start_state(phase: BrowserStartPhase, attempt: u64) -> BrowserStart {
        let child = exited_child();
        let root = std::env::temp_dir();
        match phase {
            BrowserStartPhase::Spawned => BrowserStart::Spawned {
                attempt,
                child,
                root,
            },
            BrowserStartPhase::Listening => BrowserStart::Listening {
                attempt,
                child,
                root,
                lines: channel().1,
            },
            BrowserStartPhase::CdpFound => BrowserStart::CdpFound {
                attempt,
                child,
                root,
                lines: channel().1,
                wsurl: "ws://127.0.0.1/".into(),
            },
            BrowserStartPhase::Connected => BrowserStart::Connected {
                child,
                root,
                ws: test_ws(),
            },
        }
    }

    #[test]
    fn site_resolution_serves_index_extensionless_and_refuses_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("pricing.html"), "pricing").unwrap();
        fs::write(root.join("docs/index.html"), "docs").unwrap();
        assert_eq!(
            resolve_site_file(&root, "/").unwrap(),
            fs::canonicalize(root.join("index.html")).unwrap()
        );
        assert_eq!(
            resolve_site_file(&root, "/pricing").unwrap(),
            fs::canonicalize(root.join("pricing.html")).unwrap()
        );
        assert_eq!(
            resolve_site_file(&root, "/pricing.html").unwrap(),
            fs::canonicalize(root.join("pricing.html")).unwrap()
        );
        assert_eq!(
            resolve_site_file(&root, "/docs/").unwrap(),
            fs::canonicalize(root.join("docs/index.html")).unwrap()
        );
        assert!(resolve_site_file(&root, "/../index.html").is_none());
        assert!(resolve_site_file(&root, "/%2e%2e/index.html").is_none());
        assert!(resolve_site_file(&root, "/%2E%2E/index.html").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn site_resolution_refuses_a_symlink_outside_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        let outside = tmp.path().join("outside.html");
        fs::create_dir_all(&root).unwrap();
        fs::write(&outside, "outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked.html")).unwrap();
        assert!(resolve_site_file(&root, "/linked.html").is_none());
    }

    #[test]
    fn site_inventory_defaults_to_html_pages_and_nested_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("pricing")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("pricing/index.html"), "pricing").unwrap();
        fs::write(root.join("pricing/table.html"), "table").unwrap();
        fs::write(root.join("asset.css"), "css").unwrap();
        let landing: serde_norway::Value = serde_norway::from_str("site: site\n").unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
        assert!(inventory.problems.is_empty(), "{:?}", inventory.problems);
        assert_eq!(
            inventory
                .pages
                .iter()
                .map(|x| x.rel.as_str())
                .collect::<Vec<_>>(),
            vec!["index.html", "pricing/index.html", "pricing/table.html"]
        );
        let captures = site_captures(&inventory, &tmp.path().join("book"));
        assert!(captures
            .iter()
            .any(|x| x.shot.ends_with("shots/site/index.html-390.jpg")));
        assert!(captures
            .iter()
            .any(|x| x.shot.ends_with("shots/site/pricing-1280.jpg")));
        assert!(captures
            .iter()
            .any(|x| x.shot.ends_with("shots/site/pricing/table.html-390.jpg")));
    }

    #[test]
    fn site_pages_with_index_names_have_distinct_shots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("home")).unwrap();
        fs::write(root.join("index.html"), "root").unwrap();
        fs::write(root.join("home/index.html"), "folder").unwrap();
        fs::write(root.join("home.html"), "file").unwrap();
        let landing: serde_norway::Value = serde_norway::from_str("site: site\n").unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
        let captures = site_captures(&inventory, &tmp.path().join("book"));
        for w in [390, 1280] {
            let mut shots = captures
                .iter()
                .filter(|x| x.w == w)
                .map(|x| x.shot.clone())
                .collect::<Vec<_>>();
            shots.sort();
            shots.dedup();
            assert_eq!(shots.len(), 3, "width {w}: {shots:?}");
            for stem in ["index.html", "home", "home.html"] {
                assert!(
                    shots
                        .iter()
                        .any(|x| x.ends_with(format!("shots/site/{stem}-{w}.jpg"))),
                    "missing {stem}-{w}.jpg in {shots:?}"
                );
            }
        }
    }

    #[test]
    fn site_inventory_escapes_glob_characters_in_the_folder_name() {
        for folder in ["[client] site", "a*b"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join(folder);
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("index.html"), "home").unwrap();
            let landing: serde_norway::Value =
                serde_norway::from_str(&format!("site: '{folder}'\n")).unwrap();
            let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
            assert!(
                inventory.problems.is_empty(),
                "{folder}: {:?}",
                inventory.problems
            );
            assert_eq!(
                inventory
                    .pages
                    .iter()
                    .map(|x| x.rel.as_str())
                    .collect::<Vec<_>>(),
                vec!["index.html"],
                "{folder}"
            );
        }
    }

    #[test]
    fn site_inventory_honors_pages_globs_and_deduplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("pricing")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("pricing/index.html"), "pricing").unwrap();
        fs::write(root.join("pricing/table.html"), "table").unwrap();
        let landing: serde_norway::Value = serde_norway::from_str(
            "site: site\npages:\n  - pricing/*.html\n  - pricing/index.html\n",
        )
        .unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
        assert!(inventory.problems.is_empty(), "{:?}", inventory.problems);
        assert_eq!(
            inventory
                .pages
                .iter()
                .map(|x| x.rel.as_str())
                .collect::<Vec<_>>(),
            vec!["pricing/index.html", "pricing/table.html"]
        );
        let empty: serde_norway::Value = serde_norway::from_str("site: site\npages: []\n").unwrap();
        let inventory = site_landing_inventory(empty.as_mapping().unwrap(), tmp.path());
        assert!(inventory.pages.is_empty());
        assert!(inventory
            .problems
            .iter()
            .any(|x| x.contains("parts.landing.pages")));
    }

    #[test]
    fn site_urls_roundtrip_odd_file_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(&root).unwrap();
        let rel = "odd names/100% ä=.html";
        fs::create_dir_all(root.join("odd names")).unwrap();
        fs::write(root.join(rel), "odd").unwrap();
        let server = SiteServer::start(&root).unwrap();
        let url = server.page_url(rel);
        let path = url::Url::parse(&url).unwrap().path().to_string();
        assert_eq!(
            resolve_site_file(&root, &path).unwrap(),
            fs::canonicalize(root.join(rel)).unwrap()
        );
    }

    #[test]
    fn site_server_answers_get_head_and_refuses_post() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("assets/site.css"), "body{}").unwrap();
        let server = SiteServer::start(&root).unwrap();
        let request = |head: &str| {
            let mut stream = TcpStream::connect(server.addr).unwrap();
            stream.write_all(head.as_bytes()).unwrap();
            let mut out = String::new();
            stream.read_to_string(&mut out).unwrap();
            out
        };
        let get = request("GET /assets/site.css HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(get.starts_with("HTTP/1.1 200 OK\r\n"), "{get}");
        assert!(get.contains("content-type: text/css"), "{get}");
        assert!(get.ends_with("body{}"), "{get}");
        let head = request("HEAD / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.contains("content-type: text/html"), "{head}");
        assert!(!head.ends_with("home"), "HEAD sent a body: {head}");
        let post = request("POST / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(
            post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
            "{post}"
        );
    }

    #[test]
    fn site_server_waits_for_a_slow_client_and_serves_a_large_file_slowly_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        let big = vec![b'x'; 4 * 1024 * 1024];
        fs::write(root.join("big.bin"), &big).unwrap();
        let server = SiteServer::start(&root).unwrap();

        // a client that connects but sends its request only after 100 ms
        let mut slow = TcpStream::connect(server.addr).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        slow.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        slow.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        assert!(out.ends_with("home"), "{out}");

        // a large answer read in small pieces with pauses
        let mut stream = TcpStream::connect(server.addr).unwrap();
        stream
            .write_all(b"GET /big.bin HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut got = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    got.extend_from_slice(&chunk[..n]);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("read failed: {e}"),
            }
        }
        let text = String::from_utf8_lossy(&got);
        assert!(
            text.starts_with("HTTP/1.1 200 OK\r\n"),
            "{}",
            &text[..text.len().min(80)]
        );
        let body_at = got.windows(4).position(|x| x == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(
            got.len() - body_at,
            big.len(),
            "body cut off: {} of {}",
            got.len() - body_at,
            big.len()
        );
    }

    #[test]
    fn site_server_finds_the_html_file_beside_a_folder_without_index() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("blog")).unwrap();
        fs::write(root.join("blog.html"), "blog list").unwrap();
        fs::write(root.join("blog/post.html"), "post").unwrap();
        assert_eq!(
            resolve_site_file(&root, "/blog").unwrap(),
            fs::canonicalize(root.join("blog.html")).unwrap()
        );
        assert_eq!(
            resolve_site_file(&root, "/blog/post.html").unwrap(),
            fs::canonicalize(root.join("blog/post.html")).unwrap()
        );
        // a folder with its own index still wins
        fs::write(root.join("blog/index.html"), "index").unwrap();
        assert_eq!(
            resolve_site_file(&root, "/blog").unwrap(),
            fs::canonicalize(root.join("blog/index.html")).unwrap()
        );
    }

    #[test]
    fn site_server_appends_html_to_the_whole_last_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("v1.2.html"), "changelog").unwrap();
        assert_eq!(
            resolve_site_file(&root, "/v1.2").unwrap(),
            fs::canonicalize(root.join("v1.2.html")).unwrap(),
            "the dot inside the name must not eat the .html fallback"
        );
    }

    #[test]
    fn site_inventory_pages_respect_case_and_drop_a_leading_dot_slash() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("pricing")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("pricing/table.html"), "table").unwrap();
        let cased: serde_norway::Value = serde_norway::from_str(
            "site: site
pages:
  - Pricing/*.html
",
        )
        .unwrap();
        let inventory = site_landing_inventory(cased.as_mapping().unwrap(), tmp.path());
        assert!(
            inventory.pages.is_empty(),
            "upper-case pattern matched lower-case files: {:?}",
            inventory.pages.iter().map(|x| &x.rel).collect::<Vec<_>>()
        );
        assert!(inventory
            .problems
            .iter()
            .any(|x| x == "parts.landing.pages: no match: Pricing/*.html"));
        for entry in ["./index.html", "/index.html"] {
            let yaml = format!(
                "site: site
pages:
  - '{entry}'
"
            );
            let dotted: serde_norway::Value = serde_norway::from_str(&yaml).unwrap();
            let inventory = site_landing_inventory(dotted.as_mapping().unwrap(), tmp.path());
            assert!(
                inventory.pages.iter().any(|x| x.rel == "index.html"),
                "{entry} did not find its page: {:?}",
                inventory.problems
            );
        }
    }

    #[test]
    fn site_inventory_matches_pages_against_walked_paths_and_keeps_inside_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(root.join("pricing/deep")).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        fs::write(root.join("pricing/table.html"), "table").unwrap();
        fs::write(root.join("pricing/deep/extra.html"), "extra").unwrap();
        // a link to a file inside the folder stays a page; one pointing outside does not
        let outside = tmp.path().join("outside.html");
        fs::write(&outside, "outside").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("pricing/table.html"), root.join("link.html"))
                .unwrap();
            std::os::unix::fs::symlink(&outside, root.join("out.html")).unwrap();
        }
        let landing: serde_norway::Value = serde_norway::from_str(
            "site: site
pages:
  - pricing/*.html
",
        )
        .unwrap();
        let inventory = site_landing_inventory(landing.as_mapping().unwrap(), tmp.path());
        assert!(
            inventory
                .pages
                .iter()
                .any(|x| x.rel == "pricing/table.html"),
            "{:?}",
            inventory.pages.iter().map(|x| &x.rel).collect::<Vec<_>>()
        );
        assert!(
            !inventory
                .pages
                .iter()
                .any(|x| x.rel == "pricing/deep/extra.html"),
            "* must not cross /: {:?}",
            inventory.pages.iter().map(|x| &x.rel).collect::<Vec<_>>()
        );
        let all: serde_norway::Value = serde_norway::from_str(
            "site: site
",
        )
        .unwrap();
        let inventory = site_landing_inventory(all.as_mapping().unwrap(), tmp.path());
        let rels: Vec<_> = inventory.pages.iter().map(|x| x.rel.as_str()).collect();
        assert!(
            !rels.iter().any(|x| x.contains("outside")),
            "a link pointing outside is no page: {rels:?}"
        );
        assert!(
            rels.contains(&"pricing/deep/extra.html"),
            "** crosses /: {rels:?}"
        );
        assert!(rels.contains(&"index.html"), "root page: {rels:?}");
        assert!(
            rels.iter().filter(|x| **x == "pricing/table.html").count() == 1,
            "the link does not double the page: {rels:?}"
        );
    }

    #[test]
    fn site_server_stops_when_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("site");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("index.html"), "home").unwrap();
        let mut server = SiteServer::start(&root).unwrap();
        let thread = server.thread.take().unwrap();
        drop(server);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !thread.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "the server thread did not end within 5s of the drop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn browser_start_event(phase: BrowserStartPhase, attempt: u64) -> BrowserStartEvent {
        match phase {
            BrowserStartPhase::Listening => BrowserStartEvent::StderrOpened {
                attempt,
                lines: channel().1,
            },
            BrowserStartPhase::CdpFound => BrowserStartEvent::CdpUrl {
                attempt,
                wsurl: "ws://127.0.0.1/".into(),
            },
            BrowserStartPhase::Connected => BrowserStartEvent::Connected {
                attempt,
                ws: test_ws(),
            },
            BrowserStartPhase::Spawned => panic!("no browser-start event starts at Spawned"),
        }
    }

    #[cfg(unix)]
    fn linked_socket_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("appbook-chrome-test");
        let profile = root.join("p");
        let sockets = t.path().join("chromium-sockets");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&sockets).unwrap();
        (t, root, sockets)
    }

    #[cfg(unix)]
    #[test]
    fn chrome_tree_removes_the_exact_linked_socket_folder() {
        let (_t, root, sockets) = linked_socket_fixture();
        fs::write(sockets.join("SingletonSocket"), "").unwrap();
        fs::write(sockets.join("SingletonCookie"), "").unwrap();
        std::os::unix::fs::symlink(
            sockets.join("SingletonSocket"),
            root.join("p").join("SingletonSocket"),
        )
        .unwrap();

        remove_chrome_tree(&root);

        assert!(!root.exists());
        assert!(!sockets.exists());
    }

    #[cfg(unix)]
    #[test]
    fn chrome_tree_leaves_a_linked_socket_folder_with_extra_files() {
        let (_t, root, sockets) = linked_socket_fixture();
        fs::write(sockets.join("SingletonSocket"), "").unwrap();
        fs::write(sockets.join("SingletonCookie"), "").unwrap();
        fs::write(sockets.join("extra"), "").unwrap();
        std::os::unix::fs::symlink(
            sockets.join("SingletonSocket"),
            root.join("p").join("SingletonSocket"),
        )
        .unwrap();

        remove_chrome_tree(&root);

        assert!(!root.exists());
        assert!(sockets.join("extra").exists());
        assert!(!sockets.join("SingletonSocket").exists());
        assert!(!sockets.join("SingletonCookie").exists());
    }

    #[cfg(unix)]
    #[test]
    fn chrome_tree_leaves_a_dangling_socket_link_alone() {
        let (_t, root, sockets) = linked_socket_fixture();
        let missing = sockets.join("missing");
        std::os::unix::fs::symlink(
            missing.join("SingletonSocket"),
            root.join("p").join("SingletonSocket"),
        )
        .unwrap();

        remove_chrome_tree(&root);

        assert!(!root.exists());
        assert!(!missing.exists());
        assert!(sockets.exists());
    }

    #[test]
    fn browser_start_unlisted_pairs_are_refused() {
        let phases = [
            BrowserStartPhase::Spawned,
            BrowserStartPhase::Listening,
            BrowserStartPhase::CdpFound,
            BrowserStartPhase::Connected,
        ];
        let event_phases = [
            BrowserStartPhase::Listening,
            BrowserStartPhase::CdpFound,
            BrowserStartPhase::Connected,
        ];
        for from in phases {
            for event in event_phases {
                let pair = (from, event);
                if BROWSER_START_TRANSITIONS.contains(&pair) {
                    continue;
                }
                let result =
                    move_browser_start(browser_start_state(from, 7), browser_start_event(event, 7));
                let Err(refusal) = result else {
                    panic!("unlisted browser-start move {pair:?} succeeded")
                };
                assert_eq!(refusal.error, BrowserStartMoveError::Unlisted, "{pair:?}");
                assert_eq!(refusal.state.phase(), from, "{pair:?}");
            }
        }
    }

    #[test]
    fn browser_start_wrong_attempt_is_refused() {
        for (from, event) in BROWSER_START_TRANSITIONS {
            let result = move_browser_start(
                browser_start_state(*from, 7),
                browser_start_event(*event, 6),
            );
            let Err(refusal) = result else {
                panic!("late browser-start move {from:?}->{event:?} succeeded")
            };
            assert_eq!(refusal.error, BrowserStartMoveError::Late);
            assert_eq!(refusal.state.phase(), *from);
        }
    }

    #[test]
    fn browser_start_listed_moves_accept_their_own_attempt() {
        for (from, event) in BROWSER_START_TRANSITIONS {
            assert!(
                move_browser_start(
                    browser_start_state(*from, 7),
                    browser_start_event(*event, 7),
                )
                .is_ok(),
                "{from:?}->{event:?} must move"
            );
        }
    }

    #[test]
    fn chrome_never_touches_the_login_keychain() {
        assert!(CHROME_ARGS.contains(&"--use-mock-keychain"));
        assert!(CHROME_ARGS.contains(&"--password-store=basic"));
    }

    #[test]
    fn chromium_install_downloads_unpacks_and_reuses_cache() {
        let cache = tempfile::tempdir().unwrap();
        let (_, exe_name) = chrome_platform();
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut writer = zip::ZipWriter::new(&mut cursor);
            writer
                .start_file(
                    exe_name,
                    zip::write::SimpleFileOptions::default().unix_permissions(0o755),
                )
                .unwrap();
            writer.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
            writer.finish().unwrap();
        }
        let zip = cursor.into_inner();
        let calls = Cell::new(0);
        let download = |url: &str| {
            calls.set(calls.get() + 1);
            assert!(url.contains("chrome-for-testing-public"));
            assert!(url.ends_with(".zip"));
            Ok(zip.clone())
        };
        let lines = RefCell::new(Vec::<String>::new());
        let exe = {
            let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
            ensure_chromium_in(cache.path(), &mut log, &download).unwrap()
        };
        assert!(exe.exists());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "#!/bin/sh\nexit 0\n");
        assert_eq!(calls.get(), 1);
        assert_eq!(lines.borrow().len(), 1);
        assert!(lines.borrow()[0].contains("downloading Chrome for Testing"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0);
        }
        let again = {
            let mut log = |l: &str| lines.borrow_mut().push(l.to_string());
            ensure_chromium_in(cache.path(), &mut log, &download).unwrap()
        };
        assert_eq!(again, exe);
        assert_eq!(calls.get(), 1);
        assert_eq!(lines.borrow().len(), 1);
    }
}
