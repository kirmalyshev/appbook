#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct PidFileCleanup(PathBuf);

impl Drop for PidFileCleanup {
    fn drop(&mut self) {
        if let Ok(text) = fs::read_to_string(&self.0) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
        }
    }
}

thread_local! {
    static LAST_SCRIPT_OUTPUT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn record_script_output(label: &str, out: &Output) {
    let dump = format!(
        "=== last {label} ({}) ===\nstdout:\n{}\nstderr:\n{}\n=== end script output ===",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    LAST_SCRIPT_OUTPUT.with(|cell| *cell.borrow_mut() = Some(dump));
}

fn repo_dev_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("dev")
}

fn real_repo_root() -> PathBuf {
    fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap()
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to start: {e}"));
    assert!(
        out.status.success(),
        "git {:?} in {} failed:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn make_cargo_target(dir: &Path, bytes: usize) {
    fs::create_dir_all(dir.join("debug")).unwrap();
    fs::write(
        dir.join("CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(dir.join("debug/build.bin"), vec![b'b'; bytes]).unwrap();
}

struct CleanSandbox {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    main: PathBuf,
    home: PathBuf,
    stub_bin: PathBuf,
    retire_log: PathBuf,
}

impl CleanSandbox {
    fn new() -> Self {
        Self::with_prefix(".tmp")
    }

    fn with_prefix(prefix: &str) -> Self {
        LAST_SCRIPT_OUTPUT.with(|cell| *cell.borrow_mut() = None);
        let tmp = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        Self::assert_outside_real_repo(&root);

        let origin = root.join("origin.git");
        let main = root.join("main");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&main).unwrap();

        run_git(&origin, &["init", "--bare", "-b", "main"]);
        run_git(&main, &["init", "-b", "main"]);
        run_git(&main, &["config", "user.email", "test@example.com"]);
        run_git(&main, &["config", "user.name", "Test User"]);
        run_git(
            &main,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );

        fs::write(main.join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(main.join("src")).unwrap();
        fs::write(
            main.join("src/thumbs.rs"),
            "const CHROME_VERSION: &str = \"156.0.8078.4\";\n",
        )
        .unwrap();
        run_git(&main, &["add", "."]);
        run_git(&main, &["commit", "-m", "initial"]);
        run_git(&main, &["push", "-u", "origin", "main"]);

        let home = root.join("home");
        let stub_bin = root.join("bin");
        let retire_log = root.join("retire.log");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&stub_bin).unwrap();
        fs::create_dir_all(root.join("locks")).unwrap();
        write_executable(&stub_bin.join("gh"), "#!/bin/sh\nexit 0\n");

        let sb = Self {
            _tmp: tmp,
            root,
            origin,
            main,
            home,
            stub_bin,
            retire_log,
        };
        sb.install_agent_fleet_stub("");
        sb
    }

    fn install_agent_fleet_stub(&self, ps_lines: &str) {
        let main = self.main.display();
        let log = self.retire_log.display();
        let body = format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps)\n    printf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\n    {ps_lines}\n    ;;\n  retire)\n    if [ \"${{2:-}}\" = \"--worktree\" ] && [ -n \"${{3:-}}\" ]; then\n      printf '%s\\n' \"$3\" >> \"{log}\"\n      git -C \"{main}\" worktree remove \"$3\"\n    else\n      exit 2\n    fi\n    ;;\n  *) exit 0 ;;\nesac\n"
        );
        self.write_stub("agent-fleet", &body);
    }

    fn assert_outside_real_repo(path: &Path) {
        let real = real_repo_root();
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        assert!(
            !canonical.starts_with(&real),
            "test attempted to run inside the real checkout: {}",
            canonical.display()
        );
    }

    fn write_stub(&self, name: &str, body: &str) {
        write_executable(&self.stub_bin.join(name), body);
    }

    fn dot_cache(&self) -> PathBuf {
        self.home.join(".cache")
    }

    fn os_cache(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Caches")
        } else {
            self.home.join(".cache")
        }
    }

    fn chrome_cache(&self) -> PathBuf {
        self.os_cache().join("appbook/chrome")
    }

    fn lock_dir(&self) -> PathBuf {
        self.root.join("locks")
    }

    fn tmp_root(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn gate_tmp(&self) -> PathBuf {
        self.dot_cache().join("gate-tmp")
    }

    fn worktrees_dir(&self) -> PathBuf {
        self.root.join("worktrees")
    }

    fn path_env(&self) -> String {
        let base_path = std::env::var("PATH").unwrap_or_default();
        format!("{}:{base_path}", self.stub_bin.display())
    }

    fn clear_clean_env(cmd: &mut Command) {
        cmd.env_remove("APPBOOK_REPO_ROOT")
            .env_remove("APPBOOK_CLEAN_TEST_ROOT")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("AGENT_FLEET_CLEAN");
    }

    fn apply_sandbox_env(&self, cmd: &mut Command) {
        Self::clear_clean_env(cmd);
        cmd.env("PATH", self.path_env())
            .env("HOME", &self.home)
            .env("APPBOOK_CLEAN_TEST_ROOT", &self.root);
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.main, args, &[], &[])
    }

    fn run_in(
        &self,
        cwd: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
        remove_env: &[&str],
    ) -> Output {
        Self::assert_outside_real_repo(cwd);
        let mut cmd = Command::new(repo_dev_script());
        cmd.current_dir(cwd).args(args);
        self.apply_sandbox_env(&mut cmd);
        for key in remove_env {
            cmd.env_remove(key);
        }
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        let out = cmd.output().expect("failed to execute ./dev");
        record_script_output(&format!("./dev {}", args.join(" ")), &out);
        out
    }
}

impl Drop for CleanSandbox {
    fn drop(&mut self) {
        let dump = LAST_SCRIPT_OUTPUT.with(|cell| cell.borrow_mut().take());
        if std::thread::panicking() {
            if let Some(dump) = dump {
                eprintln!("{dump}");
            }
        }
    }
}

fn age_tree(path: &Path, seconds_ago: i64) {
    let when = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(seconds_ago as u64))
        .unwrap();
    let times = std::fs::FileTimes::new()
        .set_accessed(when)
        .set_modified(when);
    if path.is_dir() && !path.symlink_metadata().unwrap().file_type().is_symlink() {
        for entry in fs::read_dir(path).unwrap() {
            age_tree(&entry.unwrap().path(), seconds_ago);
        }
    }
    fs::set_times(path, times).unwrap();
}

fn pid_alive(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string()])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn live_pid_with_unreadable_environ() -> Option<u32> {
    fn usable(pid: u32) -> bool {
        pid_alive(pid)
            && fs::File::open(format!("/proc/{pid}/stat")).is_ok()
            && fs::File::open(format!("/proc/{pid}/environ")).is_err()
    }

    if usable(1) {
        return Some(1);
    }
    for entry in fs::read_dir("/proc").ok()? {
        let name = entry.ok()?.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if usable(pid) {
            return Some(pid);
        }
    }
    None
}

fn spawn_detached(cmd: &mut Command) -> Child {
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        cmd.pre_exec(|| {
            if setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().expect("failed to spawn detached test process")
}

fn stale_items(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("STALE ")?;
            let before_dash = rest.split(" — ").next()?;
            let (kind, target) = before_dash.split_once(' ')?;
            Some((kind.to_string(), target.to_string()))
        })
        .collect()
}

fn removed_items(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("REMOVED ")?;
            let before_size = rest.rsplit_once(" (")?.0;
            let (kind, target) = before_size.split_once(' ')?;
            Some((kind.to_string(), target.to_string()))
        })
        .collect()
}

fn branch_exists(repo: &Path, name: &str) -> bool {
    Command::new("git")
        .current_dir(repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn dev_usage_no_args_and_help() {
    let sb = CleanSandbox::new();
    let non_git = sb.root.join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();

    let out_no_args = sb.run_in(&non_git, &[], &[], &[]);
    assert!(out_no_args.status.success());
    let text = String::from_utf8_lossy(&out_no_args.stdout);
    assert!(text.contains("./dev clean"), "got: {text}");
    assert!(
        text.contains("outside worktrees and branches"),
        "got: {text}"
    );
    assert!(text.contains("./dev help"), "got: {text}");

    let out_help = sb.run_in(&non_git, &["help"], &[], &[]);
    assert!(out_help.status.success());
    assert_eq!(out_no_args.stdout, out_help.stdout);

    let out_bad = sb.run_in(&non_git, &["does-not-exist"], &[], &[]);
    assert_eq!(out_bad.status.code(), Some(2));
}

#[test]
fn dev_clean_yes_is_unknown_and_removes_nothing() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 4_096);

    let out = sb.run(&["clean", "--yes"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unknown option for clean: --yes"),
        "stderr must name the unknown option: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(sb.main.join("target").exists());
}

#[test]
fn dev_clean_daily_fleet_skips_targets_but_pressure_and_manual_remove() {
    let sb = CleanSandbox::new();

    make_cargo_target(&sb.main.join("target"), 4_096);
    let daily = sb.run_in(&sb.main, &["clean"], &[("AGENT_FLEET_CLEAN", "daily")], &[]);
    let daily_out = String::from_utf8_lossy(&daily.stdout);
    assert!(daily.status.success(), "daily clean failed:\n{daily_out}");
    assert!(
        daily_out.contains("KEEP target/ removal skipped for daily fleet sweep"),
        "daily sweep must say why targets stay:\n{daily_out}"
    );
    assert!(!daily_out.contains("STALE target "));
    assert!(sb.main.join("target").exists());

    let pressure = sb.run_in(
        &sb.main,
        &["clean"],
        &[("AGENT_FLEET_CLEAN", "pressure")],
        &[],
    );
    let pressure_out = String::from_utf8_lossy(&pressure.stdout);
    assert!(
        pressure.status.success(),
        "pressure clean failed:\n{pressure_out}"
    );
    assert!(
        pressure_out.contains(&format!("REMOVED target {}/target", sb.main.display())),
        "pressure sweep must remove the rebuildable target:\n{pressure_out}"
    );
    assert!(!sb.main.join("target").exists());

    make_cargo_target(&sb.main.join("target"), 4_096);
    let manual = sb.run(&["clean"]);
    let manual_out = String::from_utf8_lossy(&manual.stdout);
    assert!(
        manual.status.success(),
        "manual clean failed:\n{manual_out}"
    );
    assert!(
        manual_out.contains(&format!("REMOVED target {}/target", sb.main.display())),
        "manual clean must remove the rebuildable target:\n{manual_out}"
    );
    assert!(!sb.main.join("target").exists());
}

#[test]
fn dev_clean_script_holds_no_forbidden_commands() {
    let script =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/dev.sh"))
            .unwrap();
    let code_lines: String = script
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in [
        "kill ",
        "kill\t",
        "worktree remove",
        "worktree prune",
        "update-ref",
    ] {
        assert!(
            !code_lines.contains(forbidden),
            "scripts/dev.sh must not contain {forbidden:?}"
        );
    }
}

#[test]
fn dev_clean_never_falls_back_to_script_repo_and_accepts_explicit_repo_root() {
    let sb = CleanSandbox::new();
    let non_git = sb.root.join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();

    make_cargo_target(&sb.main.join("target"), 4_096);

    let args = &["clean"][..];
    let out = sb.run_in(&non_git, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "must fail outside git repo:\n{stdout}"
    );
    assert!(stderr.contains("not inside a git repository"), "{stderr}");
    assert!(!stdout.contains("STALE ") && !stdout.contains("REMOVED "));

    let bad_explicit = sb.run_in(
        &non_git,
        &["clean"],
        &[("APPBOOK_REPO_ROOT", non_git.to_str().unwrap())],
        &[],
    );
    assert!(!bad_explicit.status.success());

    let explicit = sb.run_in(
        &non_git,
        &["clean"],
        &[("APPBOOK_REPO_ROOT", sb.main.to_str().unwrap())],
        &[],
    );
    assert!(
        explicit.status.success(),
        "explicit APPBOOK_REPO_ROOT failed:\n{}\n{}",
        String::from_utf8_lossy(&explicit.stdout),
        String::from_utf8_lossy(&explicit.stderr)
    );
    assert!(!sb.main.join("target").exists());
}

#[test]
fn dev_clean_sandbox_guard_refuses_mismatched_roots_and_non_user_home() {
    let target = CleanSandbox::new();
    let other = CleanSandbox::new();

    make_cargo_target(&target.main.join("target"), 8_192);
    run_git(&target.main, &["branch", "br-merged-guard"]);

    let assert_refused = |label: &str, out: Output, expected_snippet: &str| {
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !out.status.success(),
            "{label} must be refused:\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("REFUSED ") && stdout.contains(expected_snippet),
            "{label} plan must report refusal ({expected_snippet}):\nstdout:\n{stdout}"
        );
        assert!(!stdout.contains("STALE ") && !stdout.contains("REMOVED "));
        assert!(target.main.join("target").exists());
        assert!(branch_exists(&target.main, "br-merged-guard"));
    };

    let args = &["clean"][..];
    assert_refused(
        "repo outside test root",
        other.run_in(&target.main, args, &[], &[]),
        "does not lie inside APPBOOK_CLEAN_TEST_ROOT",
    );
    assert_refused(
        "HOME outside test root",
        target.run_in(
            &target.main,
            args,
            &[("HOME", other.home.to_str().unwrap())],
            &[],
        ),
        "HOME",
    );
    assert_refused(
        "XDG_CACHE_HOME outside test root",
        target.run_in(
            &target.main,
            args,
            &[("XDG_CACHE_HOME", other.dot_cache().to_str().unwrap())],
            &[],
        ),
        "XDG_CACHE_HOME",
    );
    assert_refused(
        "test root is /tmp",
        target.run_in(
            &target.main,
            args,
            &[("APPBOOK_CLEAN_TEST_ROOT", "/tmp")],
            &[],
        ),
        "not a throwaway root",
    );
    if let Ok(real_home) = std::env::var("HOME") {
        assert_refused(
            "test root contains real home",
            target.run_in(
                &target.main,
                args,
                &[("APPBOOK_CLEAN_TEST_ROOT", &real_home)],
                &[],
            ),
            "contains the user's real home",
        );
    }
    assert_refused(
        "non-user HOME without test root",
        target.run_in(&target.main, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]),
        "APPBOOK_CLEAN_TEST_ROOT is not set",
    );

    let cross_wt = other.root.join("cross-wt");
    run_git(
        &target.main,
        &["worktree", "add", "--detach", cross_wt.to_str().unwrap()],
    );
    make_cargo_target(&cross_wt.join("target"), 4_096);
    let args = &["clean"][..];
    let out = other.run_in(&cross_wt, args, &[], &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success());
    assert!(stdout.contains("REFUSED ") && stdout.contains("git dir"));
    assert!(cross_wt.join("target").exists());
    run_git(
        &target.main,
        &["worktree", "remove", "--force", cross_wt.to_str().unwrap()],
    );
}

#[test]
fn dev_clean_end_to_end_applies_and_keeps() {
    let sb = CleanSandbox::new();

    make_cargo_target(&sb.main.join("target"), 16_384);

    // 1. Merged + idle worktree (tip on origin/main) -> retired via agent-fleet, branch via -d.
    let wt_merged = sb.root.join("wt-merged");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-merged",
            wt_merged.to_str().unwrap(),
        ],
    );
    make_cargo_target(&wt_merged.join("target"), 8_192);

    // 2. Cherry-picked worktree (diverged commit cherry-picked onto main, no merged PR) -> KEPT unmerged.
    let wt_cherry = sb.root.join("wt-cherry");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-cherry",
            wt_cherry.to_str().unwrap(),
        ],
    );
    fs::write(wt_cherry.join("cherry.txt"), "hello cherry\n").unwrap();
    run_git(&wt_cherry, &["add", "cherry.txt"]);
    run_git(&wt_cherry, &["commit", "-m", "cherry change"]);
    let cherry_sha = run_git(&wt_cherry, &["rev-parse", "HEAD"]);
    fs::write(sb.main.join("main-diverge.txt"), "diverge\n").unwrap();
    run_git(&sb.main, &["add", "main-diverge.txt"]);
    run_git(
        &sb.main,
        &["commit", "-m", "diverge main before cherry-pick"],
    );
    run_git(&sb.main, &["cherry-pick", &cherry_sha]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // 3. Squash-merged worktree -> retired via agent-fleet, branch via -D.
    let wt_squash = sb.root.join("wt-squash");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-squash",
            wt_squash.to_str().unwrap(),
        ],
    );
    fs::write(wt_squash.join("sq1.txt"), "part 1\n").unwrap();
    run_git(&wt_squash, &["add", "sq1.txt"]);
    run_git(&wt_squash, &["commit", "-m", "squash part 1"]);
    fs::write(wt_squash.join("sq2.txt"), "part 2\n").unwrap();
    run_git(&wt_squash, &["add", "sq2.txt"]);
    run_git(&wt_squash, &["commit", "-m", "squash part 2"]);
    let wt_squash_tip = run_git(&wt_squash, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["branch", "br-copy-squash", &wt_squash_tip]);

    // 4. Standalone squash-merged branch + reused branch.
    run_git(&sb.main, &["checkout", "-b", "br-squash"]);
    fs::write(sb.main.join("br_sq.txt"), "squash branch\n").unwrap();
    run_git(&sb.main, &["add", "br_sq.txt"]);
    run_git(&sb.main, &["commit", "-m", "br squash"]);
    let br_squash_tip = run_git(&sb.main, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["checkout", "main"]);

    run_git(&sb.main, &["checkout", "-b", "br-reused"]);
    fs::write(sb.main.join("reused1.txt"), "old\n").unwrap();
    run_git(&sb.main, &["add", "reused1.txt"]);
    run_git(&sb.main, &["commit", "-m", "reused old"]);
    let br_reused_old_tip = run_git(&sb.main, &["rev-parse", "HEAD"]);
    fs::write(sb.main.join("reused2.txt"), "new work\n").unwrap();
    run_git(&sb.main, &["add", "reused2.txt"]);
    run_git(&sb.main, &["commit", "-m", "reused new"]);
    run_git(&sb.main, &["checkout", "main"]);

    // 5. Dirty, unmerged, live-agent, and active-process worktrees -> all kept.
    let wt_dirty = sb.root.join("wt-dirty");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-dirty",
            wt_dirty.to_str().unwrap(),
        ],
    );
    fs::write(wt_dirty.join(".gitignore"), "target/\n# dirty\n").unwrap();
    fs::write(wt_dirty.join("untracked.txt"), "unsaved\n").unwrap();

    let wt_unmerged = sb.root.join("wt-unmerged");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-unmerged",
            wt_unmerged.to_str().unwrap(),
        ],
    );
    fs::write(wt_unmerged.join("wip.txt"), "wip\n").unwrap();
    run_git(&wt_unmerged, &["add", "wip.txt"]);
    run_git(&wt_unmerged, &["commit", "-m", "wip unmerged"]);
    make_cargo_target(&wt_unmerged.join("target"), 12_288);

    let wt_agent = sb.root.join("dv-30");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "dv-30", wt_agent.to_str().unwrap()],
    );
    make_cargo_target(&wt_agent.join("target"), 8_192);

    let wt_busy = sb.root.join("wt-busy");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-busy",
            wt_busy.to_str().unwrap(),
        ],
    );
    let _busy_guard = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .current_dir(&wt_busy)
            .spawn()
            .expect("failed to spawn sleep in wt-busy"),
    );

    // 6. Chrome cache + locks.
    let old_chrome = sb.chrome_cache().join("131.0.6778.87");
    let pinned_chrome = sb.chrome_cache().join("156.0.8078.4");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::create_dir_all(&pinned_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), vec![b'c'; 24_576]).unwrap();
    fs::write(pinned_chrome.join("chrome"), vec![b'p'; 24_576]).unwrap();

    let dead_lock = sb.lock_dir().join("stale.lock");
    let live_lock = sb.lock_dir().join("active.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::create_dir_all(&live_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    fs::write(live_lock.join("pid"), format!("{}\n", std::process::id())).unwrap();

    sb.write_stub(
        "gh",
        &format!(
            "#!/bin/sh\nprintf 'wt-squash\\t{wt_squash_tip}\\t42\\n'\nprintf 'br-squash\\t{br_squash_tip}\\t43\\n'\nprintf 'br-reused\\t{br_reused_old_tip}\\t44\\n'\n"
        ),
    );
    sb.install_agent_fleet_stub(
        "printf 'agent:host/appbook/dv-30 working 5m devin impl appbook-lead - task:appbook/30\\n'",
    );

    let clean = sb.run(&["clean"]);
    let clean_out = String::from_utf8_lossy(&clean.stdout);
    assert!(
        clean.status.success(),
        "clean failed:\n{clean_out}\n{}",
        String::from_utf8_lossy(&clean.stderr)
    );

    assert!(clean_out.contains(&format!("KEEP {} main checkout", sb.main.display())));
    assert!(clean_out.contains(&format!("KEEP {} 2 uncommitted files", wt_dirty.display())));
    assert!(clean_out.contains(&format!(
        "KEEP {} unmerged (wt-unmerged)",
        wt_unmerged.display()
    )));
    assert!(clean_out.contains(&format!("KEEP {} live agent dv-30", wt_agent.display())));
    assert!(clean_out.contains(&format!(
        "KEEP {}/target live agent dv-30",
        wt_agent.display()
    )));
    assert!(clean_out.contains(&format!("KEEP {} active process pid ", wt_busy.display())));
    assert!(clean_out.contains("KEEP branch br-reused unmerged"));
    assert!(clean_out.contains(&format!(
        "KEEP {} pinned Chrome version (156.0.8078.4)",
        pinned_chrome.display()
    )));
    assert!(clean_out.contains(&format!(
        "KEEP {} held by pid {}",
        live_lock.display(),
        std::process::id()
    )));

    assert!(clean_out.contains(&format!(
        "KEEP {} unmerged (wt-cherry)",
        wt_cherry.display()
    )));
    let planned = stale_items(&clean_out);
    let has = |kind: &str, target: &str| planned.iter().any(|(k, t)| k == kind && t == target);
    assert!(has("worktree", wt_merged.to_str().unwrap()));
    assert!(!has("worktree", wt_cherry.to_str().unwrap()));
    assert!(has("worktree", wt_squash.to_str().unwrap()));
    assert!(has("branch", "wt-merged"));
    assert!(!has("branch", "wt-cherry"));
    assert!(has("branch", "wt-squash"));
    assert!(has("branch", "br-squash"));
    assert!(has("branch", "br-copy-squash"));
    assert!(has("target", sb.main.join("target").to_str().unwrap()));
    assert!(has("target", wt_unmerged.join("target").to_str().unwrap()));
    assert!(!has("target", wt_merged.join("target").to_str().unwrap()));
    assert!(!has("target", wt_agent.join("target").to_str().unwrap()));
    assert!(has("chrome", old_chrome.to_str().unwrap()));
    assert!(has("lock", dead_lock.to_str().unwrap()));
    assert_eq!(removed_items(&clean_out), planned);

    let retired = fs::read_to_string(&sb.retire_log).unwrap();
    assert!(retired.contains(wt_merged.to_str().unwrap()));
    assert!(!retired.contains(wt_cherry.to_str().unwrap()));
    assert!(retired.contains(wt_squash.to_str().unwrap()));

    assert!(!wt_merged.exists() && wt_cherry.exists() && !wt_squash.exists());
    assert!(!branch_exists(&sb.main, "wt-merged"));
    assert!(branch_exists(&sb.main, "wt-cherry"));
    assert!(!branch_exists(&sb.main, "wt-squash"));
    assert!(!branch_exists(&sb.main, "br-squash"));
    assert!(!branch_exists(&sb.main, "br-copy-squash"));
    assert!(!sb.main.join("target").exists() && !wt_unmerged.join("target").exists());
    assert!(!old_chrome.exists() && !dead_lock.exists());
    assert!(wt_dirty.exists() && wt_unmerged.exists() && wt_agent.join("target").exists());
    assert!(wt_busy.exists() && pinned_chrome.exists() && live_lock.exists());

    let second = sb.run(&["clean"]);
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stdout).contains("Nothing stale (0 B)."));
}

#[test]
fn dev_clean_names_stale_worktree_when_agent_fleet_missing() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-no-fleet");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-no-fleet", wt.to_str().unwrap()],
    );
    // Remove agent-fleet from PATH by building a minimal PATH without agent-fleet.
    fs::remove_file(sb.stub_bin.join("agent-fleet")).unwrap();
    let filtered_path = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|dir| !Path::new(dir).join("agent-fleet").exists())
        .collect::<Vec<_>>()
        .join(":");
    let path_env = format!("{}:{filtered_path}", sb.stub_bin.display());

    let out = sb.run_in(&sb.main, &["clean"], &[("PATH", &path_env)], &[]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "LEAVE worktree {} — tip is on origin/main; agent-fleet not found",
            wt.display()
        )),
        "expected LEAVE when agent-fleet missing:\n{stdout}"
    );
    assert!(
        wt.exists(),
        "worktree must not be deleted without agent-fleet"
    );
    assert!(branch_exists(&sb.main, "wt-no-fleet"));
}

#[test]
fn dev_clean_skips_target_when_cargo_is_running_in_worktree() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 8_192);

    let _cargo_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args(["-c", "sleep 60; :"])
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn fake cargo"),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target running cargo/rustc",
            sb.main.display()
        )),
        "expected running cargo/rustc KEEP:\n{stdout}"
    );
    assert!(sb.main.join("target").exists());
}

#[test]
fn dev_clean_keeps_linked_worktree_target_while_any_process_has_cwd_there() {
    let sb = CleanSandbox::new();

    // Main checkout: non-cargo process in cwd does not block cleaning main/target/.
    make_cargo_target(&sb.main.join("target"), 8_192);
    let _main_sleep = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn sleep in main"),
    );

    // Linked worktree with no matching agent name, but a process with cwd inside it -> target/ kept.
    let wt_active = sb.root.join("wt-handover");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-handover",
            wt_active.to_str().unwrap(),
        ],
    );
    make_cargo_target(&wt_active.join("target"), 8_192);
    let _wt_sleep = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .current_dir(&wt_active)
            .spawn()
            .expect("failed to spawn sleep in linked worktree"),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target active process pid ",
            wt_active.display()
        )),
        "linked worktree target/ must be kept while a process has cwd there:\n{stdout}"
    );
    assert!(
        wt_active.join("target").exists(),
        "linked worktree target/ was deleted while a process was in it"
    );
    assert!(
        !sb.main.join("target").exists(),
        "main checkout target/ should still be cleaned when only a non-cargo process is in main"
    );
}

#[test]
fn dev_clean_sweeps_only_appbook_temp_and_keeps_browser_and_held_entries() {
    let sb = CleanSandbox::new();
    let tmp_root = sb.tmp_root();
    fs::create_dir_all(&tmp_root).unwrap();

    let old_profile = tmp_root.join("appbook-chrome-1000001");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    let old_clean_work = tmp_root.join("appbook-dev-clean.old001");
    fs::create_dir_all(&old_clean_work).unwrap();
    fs::write(old_clean_work.join("plan.tsv"), b"old").unwrap();
    age_tree(&old_clean_work, 2 * 86400);

    let old_chrome_file = tmp_root.join(".com.google.Chrome.old000");
    fs::write(&old_chrome_file, b"old").unwrap();
    age_tree(&old_chrome_file, 2 * 86400);
    let old_chromium_file = tmp_root.join(".org.chromium.Chromium.old000");
    fs::write(&old_chromium_file, b"old").unwrap();
    age_tree(&old_chromium_file, 2 * 86400);
    let old_browser_dir = tmp_root.join("playwright_chromiumdev_profile-old");
    fs::create_dir_all(&old_browser_dir).unwrap();
    fs::write(old_browser_dir.join("Local State"), b"old").unwrap();
    age_tree(&old_browser_dir, 2 * 86400);
    let non_numeric_profile = tmp_root.join("appbook-chrome-manual");
    fs::create_dir_all(&non_numeric_profile).unwrap();
    fs::write(non_numeric_profile.join("Local State"), b"old").unwrap();
    age_tree(&non_numeric_profile, 2 * 86400);

    let held_profile = tmp_root.join("appbook-chrome-1000002");
    fs::create_dir_all(&held_profile).unwrap();
    fs::write(held_profile.join("open-file"), b"held").unwrap();
    age_tree(&held_profile, 2 * 86400);
    let _held_open = fs::File::open(held_profile.join("open-file")).unwrap();

    let linked = tmp_root.join("appbook-chrome-1000003");
    symlink(&held_profile, &linked).unwrap();

    let fresh_profile = tmp_root.join("appbook-chrome-1000004");
    fs::create_dir_all(&fresh_profile).unwrap();
    fs::write(fresh_profile.join("young-file"), b"young").unwrap();

    let clean = sb.run(&["clean"]);
    let clean_out = String::from_utf8_lossy(&clean.stdout);
    assert!(clean.status.success(), "clean failed:\n{clean_out}");
    assert!(clean_out.contains(&format!("STALE temp-group {} ", tmp_root.display())));
    assert!(clean_out.contains(&format!("KEEP {} held by process", held_profile.display())));
    assert!(clean_out.contains(&format!("KEEP {} symlink temp entry", linked.display())));
    assert!(clean_out.contains(&format!(
        "KEEP {} 1 young appbook temp entry younger than 86400s",
        tmp_root.display()
    )));
    assert!(!old_profile.exists() && !old_clean_work.exists());
    assert!(old_chrome_file.exists() && old_chromium_file.exists());
    assert!(old_browser_dir.exists() && non_numeric_profile.exists());
    assert!(held_profile.exists() && linked.exists() && fresh_profile.exists());
}

#[test]
fn dev_clean_shared_targets_require_cargo_marker_no_git_and_count_outermost_once() {
    let sb = CleanSandbox::new();
    let cache = sb.dot_cache();
    fs::create_dir_all(&cache).unwrap();

    // 1. Real shared target with CACHEDIR.TAG AND a nested target marker inside debug/ -> counted ONCE.
    let nested_outer = cache.join("appbook-target");
    fs::create_dir_all(nested_outer.join("debug")).unwrap();
    fs::write(
        nested_outer.join("CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(nested_outer.join("debug/CACHEDIR.TAG"), b"nested").unwrap();
    fs::write(nested_outer.join("debug/.rustc_info.json"), b"{}").unwrap();
    fs::write(nested_outer.join("debug/build.bin"), vec![b'i'; 8_192]).unwrap();
    age_tree(&nested_outer, 8 * 86400);

    // 2. Real shared target with .rustc_info.json -> removed.
    let rustc_marker = cache.join("appbook-cargo-target");
    fs::create_dir_all(rustc_marker.join("debug")).unwrap();
    fs::write(rustc_marker.join(".rustc_info.json"), b"{}").unwrap();
    age_tree(&rustc_marker, 8 * 86400);

    // 3. Git clone named *appbook*target* with release/ AND even CACHEDIR.TAG -> NEVER removed (Finding 5).
    let git_clone = cache.join("appbook-target-fix");
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            git_clone.to_str().unwrap(),
        ],
    );
    fs::create_dir_all(git_clone.join("release")).unwrap();
    fs::write(git_clone.join("release/notes.md"), b"important\n").unwrap();
    fs::write(git_clone.join("CACHEDIR.TAG"), b"trap").unwrap();
    age_tree(&git_clone, 8 * 86400);

    // 4. Plain directory with debug/ only and no cargo marker -> NEVER removed (Finding 5).
    let debug_only = cache.join("appbook-target-plain");
    fs::create_dir_all(debug_only.join("debug")).unwrap();
    fs::write(debug_only.join("debug/notes.txt"), b"not cargo").unwrap();
    age_tree(&debug_only, 8 * 86400);

    // 5. Held shared targets (open file + --target-dir arg; plus CARGO_TARGET_DIR env on Linux).
    let held_open_dir = cache.join("appbook-target-held-open");
    fs::create_dir_all(held_open_dir.join("debug")).unwrap();
    fs::write(held_open_dir.join("CACHEDIR.TAG"), b"cargo").unwrap();
    fs::write(held_open_dir.join("debug/open.o"), b"held").unwrap();
    age_tree(&held_open_dir, 8 * 86400);
    let _held_open_file = fs::File::open(held_open_dir.join("debug/open.o")).unwrap();

    #[cfg(target_os = "linux")]
    let held_env = cache.join("appbook-target-held-env");
    #[cfg(target_os = "linux")]
    let _held_env_guard = {
        fs::create_dir_all(held_env.join("debug")).unwrap();
        fs::write(held_env.join("CACHEDIR.TAG"), b"cargo").unwrap();
        age_tree(&held_env, 8 * 86400);
        KillOnDrop(
            Command::new("/bin/sh")
                .arg0("cargo")
                .args(["-c", "sleep 60; :"])
                .env("CARGO_TARGET_DIR", &held_env)
                .current_dir(&sb.main)
                .spawn()
                .unwrap(),
        )
    };

    let held_args = cache.join("appbook-target-held-args");
    fs::create_dir_all(held_args.join("debug")).unwrap();
    fs::write(held_args.join("CACHEDIR.TAG"), b"cargo").unwrap();
    age_tree(&held_args, 8 * 86400);
    let _held_args_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args([
                "-c",
                "sleep 60; :",
                "cargo",
                "--target-dir",
                held_args.to_str().unwrap(),
            ])
            .current_dir(&sb.main)
            .spawn()
            .unwrap(),
    );

    // 6. Young shared target (< 7d) -> KEPT with age and size (never silent).
    let young = cache.join("appbook-target-young");
    fs::create_dir_all(young.join("debug")).unwrap();
    fs::write(young.join("CACHEDIR.TAG"), b"cargo").unwrap();
    fs::write(young.join("debug/fresh.bin"), vec![b'y'; 4_096]).unwrap();

    // 7. Another project's target cache -> untouched.
    let other = cache.join("other-cargo-target");
    fs::create_dir_all(other.join("debug")).unwrap();
    fs::write(other.join("CACHEDIR.TAG"), b"cargo").unwrap();
    age_tree(&other, 8 * 86400);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");

    // Outermost target counted ONCE (Finding 8).
    let stale_shared: Vec<_> = stale_items(&stdout)
        .into_iter()
        .filter(|(k, _)| k == "shared-target")
        .map(|(_, t)| t)
        .collect();
    assert_eq!(
        stale_shared
            .iter()
            .filter(|t| t.starts_with(nested_outer.to_str().unwrap()))
            .count(),
        1,
        "nested shared target must be counted once, got: {stale_shared:?}\n{stdout}"
    );
    assert!(stale_shared.contains(&rustc_marker.to_str().unwrap().to_string()));
    assert!(!nested_outer.exists() && !rustc_marker.exists());

    // Source clone and debug-only dir MUST survive (Finding 5).
    assert!(git_clone.exists() && git_clone.join("release/notes.md").exists());
    assert!(debug_only.exists() && debug_only.join("debug/notes.txt").exists());
    assert!(held_open_dir.exists() && held_args.exists() && young.exists() && other.exists());
    assert!(stdout.contains(&format!(
        "KEEP {} shared cargo target held by process (open file)",
        held_open_dir.display()
    )));
    #[cfg(target_os = "linux")]
    {
        assert!(held_env.exists());
        assert!(stdout.contains(&format!(
            "KEEP {} shared cargo target held by process",
            held_env.display()
        )));
    }
    assert!(stdout.contains(&format!(
        "KEEP {} shared cargo target held by process",
        held_args.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {} shared cargo target younger than 7d (age ",
        young.display()
    )));
}

#[test]
fn dev_clean_darwin_uses_dot_cache_and_cleans_targets_without_procfs() {
    let sb = CleanSandbox::new();
    #[cfg(not(target_os = "macos"))]
    {
        sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
        sb.write_stub(
            "lsof",
            "#!/bin/sh\nprintf 'p1\\nfcwd\\nn/\\nftxt\\nn/sbin/launchd\\n'\n",
        );
    }

    // Finding 6: main target/ must be cleaned on macOS without procfs.
    make_cargo_target(&sb.main.join("target"), 8_192);

    // Browser builds live under ~/Library/Caches/appbook/chrome on Darwin.
    let lib_chrome = sb.home.join("Library/Caches/appbook/chrome");
    let old_chrome = lib_chrome.join("131.0.6778.87");
    let pinned_chrome = lib_chrome.join("156.0.8078.4");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::create_dir_all(&pinned_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), vec![b'c'; 8_192]).unwrap();
    fs::write(pinned_chrome.join("chrome"), vec![b'p'; 8_192]).unwrap();

    // Shared targets, cache checkouts, and gate-tmp live under ~/.cache on Darwin too.
    let old_shared = sb.home.join(".cache/appbook-target");
    fs::create_dir_all(old_shared.join("debug")).unwrap();
    fs::write(old_shared.join("CACHEDIR.TAG"), b"cargo").unwrap();
    fs::write(old_shared.join("debug/build.bin"), vec![b's'; 8_192]).unwrap();
    age_tree(&old_shared, 8 * 86400);

    let young_shared = sb.home.join(".cache/appbook/target");
    fs::create_dir_all(young_shared.join("debug")).unwrap();
    fs::write(young_shared.join("CACHEDIR.TAG"), b"cargo").unwrap();
    fs::write(young_shared.join("debug/fresh.bin"), vec![b'y'; 4_096]).unwrap();
    age_tree(&young_shared, 2 * 3600);

    let cache_checkout = sb.home.join(".cache/appbook-accept");
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            cache_checkout.to_str().unwrap(),
        ],
    );
    age_tree(&cache_checkout, 3 * 3600);

    let gate = sb.home.join(".cache/gate-tmp");
    fs::create_dir_all(&gate).unwrap();
    let gate_unowned = gate.join("gate.log");
    fs::write(&gate_unowned, b"other project").unwrap();
    let gate_wt = gate.join("gate.wt");
    run_git(
        &sb.main,
        &["worktree", "add", "--detach", gate_wt.to_str().unwrap()],
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "Darwin clean failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !sb.main.join("target").exists(),
        "Darwin must clean target/"
    );
    assert!(!old_chrome.exists() && pinned_chrome.exists());
    assert!(!old_shared.exists() && young_shared.exists());
    assert!(stdout.contains(&format!(
        "KEEP {} shared cargo target younger than 7d (age ",
        young_shared.display()
    )));
    assert!(
        stdout.contains(&format!(
            "LEAVE {} — appbook cache entry",
            cache_checkout.display()
        )),
        "cache checkout must only be named:\n{stdout}"
    );
    assert!(
        cache_checkout.exists(),
        "cache checkout must not be deleted"
    );
    assert!(
        stdout.contains(&format!(
            "LEAVE {} — gate-tmp entry",
            gate_unowned.display()
        )),
        "unowned gate entry must only be named:\n{stdout}"
    );
    assert!(gate_unowned.exists());
    // Proven registered worktree in gate-tmp goes via agent-fleet retire --worktree.
    assert!(!gate_wt.exists());
    assert!(fs::read_to_string(&sb.retire_log)
        .unwrap()
        .contains(gate_wt.to_str().unwrap()));
}

#[test]
fn dev_clean_names_leftover_processes_by_cwd_only_and_never_stops_them() {
    let sb = CleanSandbox::new();
    sb.install_agent_fleet_stub(
        "printf 'agent:host/appbook/dv-live working 5m devin impl appbook-lead - task:appbook/1\\n'",
    );

    let worktrees = sb.worktrees_dir();
    fs::create_dir_all(&worktrees).unwrap();
    let gone_tree = worktrees.join("dv-gone");
    let live_tree = worktrees.join("dv-live");
    fs::create_dir_all(&gone_tree).unwrap();
    fs::create_dir_all(&live_tree).unwrap();

    let gone_child = KillOnDrop(spawn_detached(
        Command::new("sleep").arg("60").current_dir(&gone_tree),
    ));
    let live_child = KillOnDrop(spawn_detached(
        Command::new("sleep").arg("60").current_dir(&live_tree),
    ));
    // Finding 1: argv containing a worktree path with punctuation must NEVER match.
    let argv_child = KillOnDrop(spawn_detached(Command::new("/bin/sh").args([
        "-c",
        "sleep 60; :",
        "sh",
        &format!("{};", live_tree.display()),
    ])));

    fs::remove_dir_all(&gone_tree).unwrap();
    fs::remove_dir_all(&live_tree).unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!("LEAVE process {} (sleep) age ", gone_child.0.id())),
        "leftover cwd process must be named with LEAVE:\n{stdout}"
    );
    assert!(stdout.contains(&format!(
        "KEEP process {} live agent dv-live",
        live_child.0.id()
    )));
    assert!(
        !stdout.contains(&format!("process {}", argv_child.0.id())),
        "argv-only process must not be matched:\n{stdout}"
    );
    assert!(!stdout.contains("STALE process "));
    assert!(
        pid_alive(gone_child.0.id()),
        "script must never stop processes"
    );
    assert!(pid_alive(live_child.0.id()));
    assert!(pid_alive(argv_child.0.id()));
}

#[test]
fn dev_clean_names_cache_checkouts_and_missing_worktrees_without_deleting() {
    let sb = CleanSandbox::new();
    let cache = sb.dot_cache();
    fs::create_dir_all(&cache).unwrap();

    // Finding 2: registered locked worktree under ~/.cache/appbook-* is decided ONLY by worktree rules.
    let locked_wt = cache.join("appbook-locked");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "appbook-locked",
            locked_wt.to_str().unwrap(),
        ],
    );
    run_git(&sb.main, &["worktree", "lock", locked_wt.to_str().unwrap()]);
    age_tree(&locked_wt, 3 * 3600);

    // Finding 3: clone with a linked worktree is only named, never deleted.
    let cache_clone = cache.join("appbook-accept");
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            cache_clone.to_str().unwrap(),
        ],
    );
    let linked = sb.root.join("linked-from-cache");
    run_git(
        &cache_clone,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    age_tree(&cache_clone, 3 * 3600);

    // Finding 4: missing worktree registration is only named, never pruned.
    let moved_wt = sb.root.join("wt-moved");
    run_git(
        &sb.main,
        &["worktree", "add", "--detach", moved_wt.to_str().unwrap()],
    );
    let gate_copy = sb.gate_tmp().join("gate.moved");
    fs::create_dir_all(sb.gate_tmp()).unwrap();
    fs::rename(&moved_wt, &gate_copy).unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!("KEEP {} worktree locked", locked_wt.display())));
    assert!(!stdout.contains(&format!("LEAVE {}", locked_wt.display())));
    assert!(stdout.contains(&format!(
        "LEAVE {} — appbook cache entry",
        cache_clone.display()
    )));
    assert!(stdout.contains(&format!(
        "LEAVE worktree {} — registration folder is missing",
        moved_wt.display()
    )));
    assert!(stdout.contains(&format!("LEAVE {} — gate-tmp entry", gate_copy.display())));
    assert!(locked_wt.exists());
    assert!(cache_clone.exists());
    // Linked worktree and moved gate checkout keep valid git metadata.
    assert!(!run_git(&linked, &["rev-parse", "HEAD"]).is_empty());
    assert!(!run_git(&gate_copy, &["rev-parse", "HEAD"]).is_empty());
}

#[test]
fn dev_clean_prunes_stale_remote_tracking_refs() {
    let sb = CleanSandbox::new();

    run_git(&sb.main, &["checkout", "-b", "gone-upstream"]);
    fs::write(sb.main.join("gone.txt"), "gone\n").unwrap();
    run_git(&sb.main, &["add", "gone.txt"]);
    run_git(&sb.main, &["commit", "-m", "gone upstream"]);
    run_git(&sb.main, &["push", "-u", "origin", "gone-upstream"]);
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["branch", "-D", "gone-upstream"]);
    run_git(&sb.origin, &["branch", "-D", "gone-upstream"]);

    let has_remote_ref = || {
        Command::new("git")
            .current_dir(&sb.main)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                "refs/remotes/origin/gone-upstream",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    assert!(has_remote_ref());
    let clean = sb.run(&["clean"]);
    let clean_out = String::from_utf8_lossy(&clean.stdout);
    assert!(clean.status.success(), "clean failed:\n{clean_out}");
    assert!(
        clean_out.contains("STALE remote-ref origin/gone-upstream — no longer exists on origin")
    );
    assert!(clean_out.contains("REMOVED remote-ref origin/gone-upstream (0 B)"));
    assert!(
        !has_remote_ref(),
        "apply must prune stale remote-tracking ref"
    );
}

#[test]
fn dev_clean_partial_output_failing_ps_and_lsof_fail_closed() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-partial");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-partial", wt.to_str().unwrap()],
    );
    make_cargo_target(&sb.main.join("target"), 4_096);
    let old_profile = sb.tmp_root().join("appbook-chrome-1000009");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    // Finding 7: lsof prints partial output AND exits 1 -> must still fail closed!
    sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
    sb.write_stub("lsof", "#!/bin/sh\nprintf 'p1\\nn/tmp\\n'\nexit 1\n");

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!(
        "KEEP {} process cwd table unreadable",
        wt.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {}/target process cwd table unreadable",
        sb.main.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {} open files unreadable",
        old_profile.display()
    )));
    assert!(wt.exists() && sb.main.join("target").exists() && old_profile.exists());

    // Finding 7: ps prints partial output AND exits 1 -> must still fail closed!
    fs::remove_file(sb.stub_bin.join("uname")).unwrap();
    fs::remove_file(sb.stub_bin.join("lsof")).unwrap();
    let dead_lock = sb.lock_dir().join("ps-partial.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    sb.write_stub("ps", "#!/bin/sh\nprintf '1 0 00:01 init\\n'\nexit 1\n");

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!("KEEP {} process table unreadable", wt.display())));
    assert!(stdout.contains(&format!(
        "KEEP {} process table unreadable",
        dead_lock.display()
    )));
    assert!(wt.exists() && dead_lock.exists());
}

#[test]
fn dev_clean_lsof_timeout_keeps_items_and_exits_zero() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-lsof-timeout");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-lsof-timeout",
            wt.to_str().unwrap(),
        ],
    );
    make_cargo_target(&sb.main.join("target"), 4_096);

    sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
    sb.write_stub("lsof", "#!/bin/sh\nexit 124\n");

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean must exit 0 on lsof timeout:\n{stdout}"
    );
    assert!(stdout.contains(&format!(
        "KEEP {} process cwd table unreadable",
        wt.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {}/target process cwd table unreadable",
        sb.main.display()
    )));
    assert!(wt.exists() && sb.main.join("target").exists());
}

#[test]
fn dev_clean_failed_inventory_tools_and_fetch_keep_dependents() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-inventory");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-inventory",
            wt.to_str().unwrap(),
        ],
    );
    sb.write_stub("gh", "#!/bin/sh\nexit 1\n");
    sb.write_stub("agent-fleet", "#!/bin/sh\nexit 1\n");

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains("KEEP merged-pull-request lookup unknown"));
    assert!(stdout.contains(&format!("KEEP {} live agents unknown", wt.display())));
    assert!(wt.exists());

    sb.write_stub("gh", "#!/bin/sh\nexit 0\n");
    sb.install_agent_fleet_stub("");
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            sb.root.join("missing-origin.git").to_str().unwrap(),
        ],
    );
    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!("KEEP {} merge status unknown", wt.display())));
    assert!(stdout.contains("KEEP remote-tracking refs fetch failed"));
    assert!(wt.exists());
}

#[test]
fn dev_clean_detached_worktrees_merged_vs_unmerged() {
    let sb = CleanSandbox::new();

    let wt_det_merged = sb.root.join("wt-det-merged");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "--detach",
            wt_det_merged.to_str().unwrap(),
        ],
    );

    let wt_det_unmerged = sb.root.join("wt-det-unmerged");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "--detach",
            wt_det_unmerged.to_str().unwrap(),
        ],
    );
    fs::write(wt_det_unmerged.join("extra.txt"), "unmerged detached\n").unwrap();
    run_git(&wt_det_unmerged, &["add", "extra.txt"]);
    run_git(&wt_det_unmerged, &["commit", "-m", "detached commit"]);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "detached clean failed:\n{stdout}");
    assert!(stdout.contains(&format!(
        "STALE worktree {} — tip is on origin/main",
        wt_det_merged.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {} unmerged (detached HEAD)",
        wt_det_unmerged.display()
    )));
    assert!(!wt_det_merged.exists() && wt_det_unmerged.exists());
}

#[test]
fn dev_clean_target_requires_cargo_marker_and_no_git_or_worktree_below() {
    let sb = CleanSandbox::new();

    // 1. target/ with cargo marker BUT containing a registered worktree inside it -> MUST be kept.
    make_cargo_target(&sb.main.join("target"), 4_096);
    let inner_wt = sb.main.join("target/inner");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-inside-target",
            inner_wt.to_str().unwrap(),
        ],
    );
    fs::write(inner_wt.join("uncommitted.txt"), "keep me\n").unwrap();

    // 2. Linked worktree with a plain target/ (no cargo marker) -> MUST be kept.
    let wt_no_marker = sb.root.join("wt-no-marker");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-no-marker",
            wt_no_marker.to_str().unwrap(),
        ],
    );
    fs::write(wt_no_marker.join("wip.txt"), "wip\n").unwrap();
    run_git(&wt_no_marker, &["add", "wip.txt"]);
    run_git(&wt_no_marker, &["commit", "-m", "unmerged"]);
    fs::create_dir_all(wt_no_marker.join("target/debug")).unwrap();
    fs::write(wt_no_marker.join("target/debug/data.txt"), b"not cargo").unwrap();

    // 3. Linked worktree with cargo marker AND a nested .git repo below target/ -> MUST be kept.
    let wt_nested_git = sb.root.join("wt-nested-git");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-nested-git",
            wt_nested_git.to_str().unwrap(),
        ],
    );
    fs::write(wt_nested_git.join("wip2.txt"), "wip2\n").unwrap();
    run_git(&wt_nested_git, &["add", "wip2.txt"]);
    run_git(&wt_nested_git, &["commit", "-m", "unmerged 2"]);
    make_cargo_target(&wt_nested_git.join("target"), 4_096);
    let nested_repo = wt_nested_git.join("target/nested-checkout");
    fs::create_dir_all(&nested_repo).unwrap();
    run_git(&nested_repo, &["init", "-b", "main"]);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!(
        "KEEP {}/target not a safe cargo target directory",
        sb.main.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {}/target not a safe cargo target directory",
        wt_no_marker.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {}/target not a safe cargo target directory",
        wt_nested_git.display()
    )));
    assert!(inner_wt.join("uncommitted.txt").exists());
    assert!(wt_no_marker.join("target/debug/data.txt").exists());
    assert!(nested_repo.join(".git").exists());
}

#[test]
fn dev_clean_keeps_cherry_picked_and_whitespace_only_branches_as_unmerged() {
    let sb = CleanSandbox::new();

    // Base YAML file on main.
    fs::write(sb.main.join("config.yaml"), "a:\n  b: 1\nc: 2\n").unwrap();
    run_git(&sb.main, &["add", "config.yaml"]);
    run_git(&sb.main, &["commit", "-m", "base yaml"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // 1. Branch `ws` indents `d: 3` under `a:` (differs from main only in whitespace).
    run_git(&sb.main, &["checkout", "-b", "ws"]);
    fs::write(sb.main.join("config.yaml"), "a:\n  b: 1\n  d: 3\nc: 2\n").unwrap();
    run_git(&sb.main, &["add", "config.yaml"]);
    run_git(&sb.main, &["commit", "-m", "indent d under a"]);

    // 2. Branch `picked` has a commit that is later cherry-picked onto origin/main.
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["checkout", "-b", "picked"]);
    fs::write(sb.main.join("picked.txt"), "picked\n").unwrap();
    run_git(&sb.main, &["add", "picked.txt"]);
    run_git(&sb.main, &["commit", "-m", "picked commit"]);
    let picked_sha = run_git(&sb.main, &["rev-parse", "HEAD"]);

    // On main: commit top-level `d: 3` AND cherry-pick `picked_sha`, then push to origin/main.
    run_git(&sb.main, &["checkout", "main"]);
    fs::write(sb.main.join("config.yaml"), "a:\n  b: 1\nd: 3\nc: 2\n").unwrap();
    run_git(&sb.main, &["add", "config.yaml"]);
    run_git(&sb.main, &["commit", "-m", "top-level d"]);
    run_git(&sb.main, &["cherry-pick", &picked_sha]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // Attach a worktree to `picked` as well.
    let wt_picked = sb.root.join("wt-picked");
    run_git(
        &sb.main,
        &["worktree", "add", wt_picked.to_str().unwrap(), "picked"],
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("KEEP branch ws unmerged"),
        "whitespace-only YAML branch must be KEPT unmerged:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("KEEP {} unmerged (picked)", wt_picked.display())),
        "cherry-picked worktree must be KEPT unmerged:\n{stdout}"
    );
    assert!(!stdout.contains("STALE branch ws"));
    assert!(!stdout.contains("STALE worktree "));
    assert!(branch_exists(&sb.main, "ws"));
    assert!(wt_picked.exists() && branch_exists(&sb.main, "picked"));

    // Standalone `picked` branch must also be KEPT unmerged.
    run_git(
        &sb.main,
        &["worktree", "remove", wt_picked.to_str().unwrap()],
    );
    let out2 = sb.run(&["clean"]);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "clean failed:\n{stdout2}");
    assert!(
        stdout2.contains("KEEP branch picked unmerged"),
        "cherry-picked branch must be KEPT unmerged:\n{stdout2}"
    );
    assert!(branch_exists(&sb.main, "picked"));
}

#[test]
fn dev_clean_skips_symlinked_fixed_shared_target_base() {
    let sb = CleanSandbox::new();
    let other_project = sb.root.join("other-projects/other/target");
    make_cargo_target(&other_project, 8_192);
    age_tree(&other_project, 8 * 86400);

    // Symlink the fixed base ~/.cache/appbook-target to another projects folder.
    let cache = sb.dot_cache();
    fs::create_dir_all(&cache).unwrap();
    let fixed_link = cache.join("appbook-target");
    symlink(sb.root.join("other-projects"), &fixed_link).unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} symlink shared-target root",
            fixed_link.display()
        )),
        "fixed symlinked base must be kept:\n{stdout}"
    );
    assert!(
        !stdout.contains("STALE shared-target "),
        "must not traverse symlinked fixed base:\n{stdout}"
    );
    assert!(
        other_project.exists(),
        "another project's target was deleted"
    );
}

#[test]
fn dev_clean_shared_target_sweep_skips_registered_worktree() {
    let sb = CleanSandbox::new();
    let cache = sb.dot_cache();
    fs::create_dir_all(&cache).unwrap();

    // Locked, unmerged worktree with a live agent under ~/.cache/appbook-target-fix,
    // with an 8-day-old target/ -> must be kept by targets section and skipped by shared sweep.
    let wt_locked = cache.join("appbook-target-fix");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "appbook-target-fix",
            wt_locked.to_str().unwrap(),
        ],
    );
    run_git(&sb.main, &["worktree", "lock", wt_locked.to_str().unwrap()]);
    make_cargo_target(&wt_locked.join("target"), 8_192);
    age_tree(&wt_locked.join("target"), 8 * 86400);

    // Idle unmerged worktree under ~/.cache/appbook-target-idle with an 8-day-old target/ ->
    // planned ONCE as `target`, NEVER also as `shared-target`.
    let wt_idle = cache.join("appbook-target-idle");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "appbook-target-idle",
            wt_idle.to_str().unwrap(),
        ],
    );
    fs::write(wt_idle.join("wip.txt"), "wip\n").unwrap();
    run_git(&wt_idle, &["add", "wip.txt"]);
    run_git(&wt_idle, &["commit", "-m", "wip"]);
    make_cargo_target(&wt_idle.join("target"), 8_192);
    age_tree(&wt_idle.join("target"), 8 * 86400);

    sb.install_agent_fleet_stub(
        "printf 'agent:host/appbook/appbook-target-fix working 5m devin impl appbook-lead - task:appbook/99\\n'",
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!(
        "KEEP {}/target live agent appbook-target-fix",
        wt_locked.display()
    )));
    assert!(
        !stdout.contains("STALE shared-target "),
        "shared target sweep must skip registered worktrees:\n{stdout}"
    );
    assert!(wt_locked.join("target").exists());
    assert!(!wt_idle.join("target").exists());
}

#[test]
fn dev_clean_refreshes_runtime_snapshot_before_each_removal() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 8_192);

    let wt = sb.root.join("wt-trigger");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-trigger", wt.to_str().unwrap()],
    );
    // While retiring wt-trigger (item 1), start a fake `cargo` process in main;
    // item 2 (main/target) must see the new process and keep main/target.
    let pid_file = sb.root.join("spawned-cargo.pid");
    let main = sb.main.display();
    let log = sb.retire_log.display();
    let pid_path = pid_file.display();
    sb.write_stub(
        "agent-fleet",
        &format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps)\n    printf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\n    ;;\n  retire)\n    printf '%s\\n' \"$3\" >> \"{log}\"\n    git -C \"{main}\" worktree remove \"$3\"\n    ( cd \"{main}\" && exec bash -c 'exec -a cargo sleep 60' ) >/dev/null 2>&1 & echo $! > \"{pid_path}\"\n    sleep 0.2\n    ;;\nesac\n"
        ),
    );
    // Ensure we clean up the spawned sleep process when the test exits.
    let _cleanup = PidFileCleanup(pid_file.clone());

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(!wt.exists(), "trigger worktree should be retired");
    assert!(
        stdout.contains(&format!(
            "KEEP target {}/target recheck: running cargo/rustc",
            sb.main.display()
        )),
        "target recheck must see cargo started during earlier apply step:\n{stdout}"
    );
    assert!(
        sb.main.join("target").exists(),
        "main/target was deleted while cargo started during apply"
    );
}

#[test]
fn dev_clean_rechecks_changed_items_before_removal() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 4_096);

    let wt = sb.root.join("wt-recheck");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-recheck", wt.to_str().unwrap()],
    );
    let dead_lock = sb.lock_dir().join("recheck.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    let old_profile = sb.tmp_root().join("appbook-chrome-2000001");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("old-state"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    // The git snapshot probe runs once while planning and once before applying.
    // On the second probe, change every planned kind that must be judged again.
    let real_git = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    let pid_file = sb.root.join("spawned-cargo.pid");
    sb.write_stub(
        "git",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" remote prune origin --dry-run \"*)\n    if [ -f \"$APPBOOK_CLEAN_TEST_ROOT/probe-seen\" ]; then\n      printf changed > \"$APPBOOK_CLEAN_TEST_ROOT/wt-recheck/changed.txt\"\n      printf '1\\n' > \"$APPBOOK_CLEAN_TEST_ROOT/locks/recheck.lock/pid\"\n      printf new > \"$APPBOOK_CLEAN_TEST_ROOT/tmp/appbook-chrome-2000001/new-state\"\n      ( cd \"$APPBOOK_CLEAN_TEST_ROOT/main\" && exec bash -c 'exec -a cargo sleep 60' ) >/dev/null 2>&1 & echo $! > \"$APPBOOK_CLEAN_TEST_ROOT/spawned-cargo.pid\"\n      sleep 0.2\n    else\n      : > \"$APPBOOK_CLEAN_TEST_ROOT/probe-seen\"\n    fi\n    ;;\nesac\nexec {real_git} \"$@\"\n"
        ),
    );
    let _cleanup = PidFileCleanup(pid_file);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP target {}/target recheck: running cargo/rustc",
            sb.main.display()
        )),
        "target recheck must see the cargo process:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP worktree {} recheck: uncommitted work since plan",
            wt.display()
        )),
        "worktree recheck must see uncommitted work:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP branch wt-recheck recheck: checked out in {}",
            wt.display()
        )),
        "branch recheck must see the checked-out branch:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP lock {} recheck: holder pid changed",
            dead_lock.display()
        )),
        "lock recheck must see the changed holder:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP temp-group {} recheck: modified since plan",
            old_profile.display()
        )),
        "temp recheck must see the changed entry:\n{stdout}"
    );
    assert!(sb.main.join("target").exists());
    assert!(wt.join("changed.txt").exists());
    assert!(branch_exists(&sb.main, "wt-recheck"));
    assert!(dead_lock.exists() && old_profile.exists());
}

#[test]
fn dev_clean_keeps_target_when_binary_inside_it_is_running() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 4_096);

    // Copy the real `sleep` binary into target/debug/sleep and run it with cwd in main
    // (not target/, not named cargo/rustc, no open fds in target/ — only exe/txt is in target/).
    let real_sleep = Command::new("sh")
        .args(["-c", "command -v sleep"])
        .output()
        .unwrap();
    let real_sleep_path = String::from_utf8_lossy(&real_sleep.stdout)
        .trim()
        .to_string();
    let target_bin = sb.main.join("target/debug/sleep");
    fs::copy(&real_sleep_path, &target_bin).unwrap();
    let mut perms = fs::metadata(&target_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&target_bin, perms).unwrap();

    let _bin_guard = KillOnDrop({
        let mut attempt = 0;
        loop {
            match Command::new(&target_bin)
                .arg("60")
                .current_dir(&sb.main)
                .spawn()
            {
                Ok(child) => break child,
                Err(e) if e.raw_os_error() == Some(26) && attempt < 20 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("failed to spawn copied binary from target/: {e}"),
            }
        }
    });

    // Native check (Linux /proc/*/exe, or macOS lsof txt).
    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target running cargo/rustc open file",
            sb.main.display()
        )),
        "running executable inside target/ must be caught:\n{stdout}"
    );
    assert!(target_bin.exists());

    // On non-macOS, also verify the simulated Darwin/lsof txt path with real lsof scoped to bin_pid.
    #[cfg(not(target_os = "macos"))]
    {
        let real_lsof = String::from_utf8_lossy(
            &Command::new("sh")
                .args(["-c", "command -v lsof"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        let bin_pid = _bin_guard.0.id();
        sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
        sb.write_stub(
            "lsof",
            &format!("#!/bin/sh\nexec {real_lsof} \"$@\" -p {bin_pid}\n"),
        );
        let out_darwin = sb.run(&["clean"]);
        let stdout_darwin = String::from_utf8_lossy(&out_darwin.stdout);
        assert!(
            out_darwin.status.success(),
            "Darwin clean failed:\n{stdout_darwin}"
        );
        assert!(
            stdout_darwin.contains(&format!(
                "KEEP {}/target running cargo/rustc open file",
                sb.main.display()
            )),
            "Darwin lsof txt must catch running executable inside target/:\n{stdout_darwin}"
        );
        assert!(target_bin.exists());
    }
}

#[test]
fn dev_clean_deletes_merged_branch_behind_head_and_keeps_missing_worktree_branch() {
    let sb = CleanSandbox::new();

    // Advance origin/main by one commit, create untracked branch `feat-merged` at origin/main,
    // then move local main back one commit so HEAD is behind origin/main.
    fs::write(sb.main.join("ahead.txt"), "ahead\n").unwrap();
    run_git(&sb.main, &["add", "ahead.txt"]);
    run_git(&sb.main, &["commit", "-m", "ahead on origin/main"]);
    run_git(&sb.main, &["push", "origin", "main"]);
    run_git(&sb.main, &["branch", "feat-merged", "HEAD"]);
    run_git(&sb.main, &["reset", "--hard", "HEAD~1"]);

    // Also create a worktree on `br-missing-wt`, then delete its directory on disk.
    let missing_wt = sb.root.join("wt-missing-dir");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "br-missing-wt",
            missing_wt.to_str().unwrap(),
        ],
    );
    fs::remove_dir_all(&missing_wt).unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("REMOVED branch feat-merged (0 B)"),
        "merged branch must be deleted even when HEAD is behind origin/main:\n{stdout}"
    );
    assert!(!branch_exists(&sb.main, "feat-merged"));
    assert!(
        stdout.contains("KEEP branch br-missing-wt worktree registration folder is missing"),
        "branch of a missing worktree registration must be KEEP, not STALE:\n{stdout}"
    );
    assert!(!stdout.contains("STALE branch br-missing-wt"));
    assert!(branch_exists(&sb.main, "br-missing-wt"));
}

#[test]
fn dev_clean_chrome_keeps_all_worktree_pins_and_fails_closed_if_unreadable() {
    let sb = CleanSandbox::new();

    // Second worktree pins a newer Chrome version 157.0.1.1 while main pins 156.0.8078.4.
    let wt_new = sb.root.join("wt-chrome-pin");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-chrome-pin",
            wt_new.to_str().unwrap(),
        ],
    );
    fs::write(
        wt_new.join("src/thumbs.rs"),
        "const CHROME_VERSION: &str = \"157.0.1.1\";\n",
    )
    .unwrap();
    run_git(&wt_new, &["add", "src/thumbs.rs"]);
    run_git(&wt_new, &["commit", "-m", "bump chrome"]);

    let cache = sb.chrome_cache();
    let old_ver = cache.join("131.0.6778.87");
    let main_ver = cache.join("156.0.8078.4");
    let wt_ver = cache.join("157.0.1.1");
    for dir in [&old_ver, &main_ver, &wt_ver] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("chrome"), vec![b'c'; 8_192]).unwrap();
    }

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains(&format!(
        "KEEP {} pinned Chrome version (156.0.8078.4)",
        main_ver.display()
    )));
    assert!(stdout.contains(&format!(
        "KEEP {} pinned Chrome version (157.0.1.1)",
        wt_ver.display()
    )));
    assert!(!old_ver.exists(), "unpinned old Chrome should be removed");
    assert!(main_ver.exists() && wt_ver.exists());

    // Now recreate an old build and make wt-chrome-pin's pin unreadable -> ALL builds must be kept.
    fs::create_dir_all(&old_ver).unwrap();
    fs::write(old_ver.join("chrome"), vec![b'c'; 8_192]).unwrap();
    fs::remove_file(wt_new.join("src/thumbs.rs")).unwrap();

    let out2 = sb.run(&["clean"]);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "clean failed:\n{stdout2}");
    assert!(
        stdout2.contains(&format!(
            "KEEP {} pinned Chrome version unknown",
            cache.display()
        )),
        "unreadable worktree pin must keep all Chrome builds:\n{stdout2}"
    );
    assert!(old_ver.exists() && main_ver.exists() && wt_ver.exists());
}

#[test]
fn dev_clean_recheck_catches_head_and_tip_changed_to_another_merged_commit() {
    let sb = CleanSandbox::new();

    // Create two merged commits on origin/main: c1 (initial) and c2 (second).
    let c1 = run_git(&sb.main, &["rev-parse", "HEAD"]);
    fs::write(sb.main.join("c2.txt"), "c2\n").unwrap();
    run_git(&sb.main, &["add", "c2.txt"]);
    run_git(&sb.main, &["commit", "-m", "second merged commit"]);
    run_git(&sb.main, &["push", "origin", "main"]);
    let c2 = run_git(&sb.main, &["rev-parse", "HEAD"]);

    // Worktree 1 (trigger) + Worktree 2 (starts at c1) + standalone branch (starts at c1).
    let wt_trigger = sb.root.join("wt-a-trigger");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-a-trigger",
            wt_trigger.to_str().unwrap(),
            &c1,
        ],
    );
    let wt_moved = sb.root.join("wt-b-moved");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-b-moved",
            wt_moved.to_str().unwrap(),
            &c1,
        ],
    );
    run_git(&sb.main, &["branch", "br-tip-moved", &c1]);

    // When retiring wt-a-trigger, move wt-b-moved's HEAD to c2 (still merged!)
    // and move br-tip-moved's tip to c2 (still merged!).
    let main = sb.main.display();
    let wt_moved_disp = wt_moved.display();
    let log = sb.retire_log.display();
    sb.write_stub(
        "agent-fleet",
        &format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps)\n    printf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\n    ;;\n  retire)\n    printf '%s\\n' \"$3\" >> \"{log}\"\n    git -C \"{main}\" worktree remove \"$3\"\n    if [ \"$3\" = \"{}\" ]; then\n      git -C \"{wt_moved_disp}\" reset --hard {c2} >/dev/null 2>&1\n      git -C \"{main}\" branch -f br-tip-moved {c2} >/dev/null 2>&1\n    fi\n    ;;\nesac\n",
            wt_trigger.display()
        ),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(!wt_trigger.exists());
    assert!(
        stdout.contains(&format!(
            "KEEP worktree {} recheck: HEAD changed since plan",
            wt_moved.display()
        )),
        "expected HEAD changed since plan recheck:\n{stdout}"
    );
    assert!(
        stdout.contains("KEEP branch br-tip-moved recheck: tip changed since plan"),
        "expected tip changed since plan recheck:\n{stdout}"
    );
    assert!(wt_moved.exists(), "worktree whose HEAD moved was retired");
    assert!(
        branch_exists(&sb.main, "br-tip-moved"),
        "branch whose tip moved was deleted"
    );
}

#[test]
fn dev_clean_gh_pr_proof_requires_base_main() {
    let sb = CleanSandbox::new();

    // Stacked branch merged into another feature branch, never into main.
    run_git(&sb.main, &["checkout", "-b", "stacked-feat"]);
    fs::write(sb.main.join("stacked.txt"), "stacked\n").unwrap();
    run_git(&sb.main, &["add", "stacked.txt"]);
    run_git(&sb.main, &["commit", "-m", "stacked work"]);
    let stacked_tip = run_git(&sb.main, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["checkout", "main"]);

    // Stub gh returns the PR ONLY when `--base main` is NOT requested (simulating a PR whose base
    // is another feature branch, not main).
    sb.write_stub(
        "gh",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" --base main \"*) exit 0 ;;\n  *) printf 'stacked-feat\\t{stacked_tip}\\t7\\n' ;;\nesac\n"
        ),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("KEEP branch stacked-feat unmerged"),
        "PR merged into a non-main base must not prove merge into main:\n{stdout}"
    );
    assert!(branch_exists(&sb.main, "stacked-feat"));
}

#[test]
fn dev_clean_fetch_conflict_reports_error_and_lists_prunable_refs() {
    let sb = CleanSandbox::new();

    // Push branch `foo`, then on origin replace `foo` with `foo/bar` to trigger a D/F fetch conflict.
    run_git(&sb.main, &["checkout", "-b", "foo"]);
    fs::write(sb.main.join("foo.txt"), "foo\n").unwrap();
    run_git(&sb.main, &["add", "foo.txt"]);
    run_git(&sb.main, &["commit", "-m", "foo"]);
    run_git(&sb.main, &["push", "-u", "origin", "foo"]);
    let foo_sha = run_git(&sb.main, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["branch", "-D", "foo"]);

    // Mutate bare origin directly so origin/foo is gone and origin/foo/bar exists.
    run_git(&sb.origin, &["branch", "-D", "foo"]);
    run_git(&sb.origin, &["branch", "foo/bar", &foo_sha]);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("KEEP remote-tracking refs fetch failed: "),
        "fetch failure must print the first line of git fetch error:\n{stdout}"
    );
    assert!(
        stdout.contains("LEAVE remote-ref origin/foo — would prune on origin (fetch failed)"),
        "stale ref named by remote prune --dry-run must be listed even when fetch failed:\n{stdout}"
    );
    // Must not auto-repair the conflict.
    let still_has_foo = Command::new("git")
        .current_dir(&sb.main)
        .args(["show-ref", "--verify", "--quiet", "refs/remotes/origin/foo"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(still_has_foo, "script must not auto-repair fetch conflict");
}

#[test]
fn dev_clean_failed_worktree_list_keeps_all_dependents() {
    let sb = CleanSandbox::new();

    run_git(&sb.main, &["branch", "br-merged-wt-fail"]);
    make_cargo_target(&sb.main.join("target"), 8_192);
    let shared = sb.dot_cache().join("appbook-target");
    make_cargo_target(&shared, 8_192);
    age_tree(&shared, 8 * 86400);
    let old_chrome = sb.chrome_cache().join("131.0.6778.87");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), vec![b'c'; 8_192]).unwrap();

    let real_git = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    sb.write_stub(
        "git",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" worktree list \"*) exit 1 ;;\n  *) exec {real_git} \"$@\" ;;\nesac\n"
        ),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(stdout.contains("KEEP worktrees worktree list unreadable"));
    assert!(stdout.contains("KEEP branch br-merged-wt-fail worktree list unreadable"));
    assert!(stdout.contains("KEEP targets worktree list unreadable"));
    assert!(stdout.contains("KEEP shared-targets worktree list unreadable"));
    assert!(stdout.contains(&format!(
        "KEEP {} worktree list unreadable",
        sb.chrome_cache().display()
    )));
    assert!(!stdout.contains("STALE "));
    assert!(branch_exists(&sb.main, "br-merged-wt-fail"));
    assert!(sb.main.join("target").exists());
    assert!(shared.exists());
    assert!(old_chrome.exists());
}

#[test]
fn dev_clean_retire_exit_zero_leaving_folder_is_keep_not_removed() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-noop-retire");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-noop-retire",
            wt.to_str().unwrap(),
        ],
    );

    // Stub exits 0 on retire without actually removing the folder.
    sb.write_stub(
        "agent-fleet",
        "#!/bin/sh\ncase \"${1:-}\" in\n  ps) printf 'AGENT STATE\\n' ;;\n  retire) exit 0 ;;\nesac\n",
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        !stdout.contains(&format!("REMOVED worktree {}", wt.display())),
        "worktree must not be reported REMOVED when folder still exists:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP worktree {} recheck: retire exited 0 but folder still exists",
            wt.display()
        )),
        "expected KEEP reason when retire left folder behind:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP branch wt-noop-retire recheck: checked out in {}",
            wt.display()
        )),
        "branch of unretired worktree must also be kept:\n{stdout}"
    );
    assert!(wt.exists() && branch_exists(&sb.main, "wt-noop-retire"));
}

#[test]
fn dev_clean_retire_refusal_is_keep_with_reason_and_keeps_branch() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-hand-made");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-hand-made",
            wt.to_str().unwrap(),
        ],
    );

    sb.write_stub(
        "agent-fleet",
        "#!/bin/sh\ncase \"${1:-}\" in\n  ps) printf 'AGENT STATE\\n' ;;\n  retire)\n    printf 'checking worktree\\n'\n    printf 'refused: worktree was not made by the fleet\\n' >&2\n    exit 1\n    ;;\nesac\n",
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "retire refusal must be KEEP, not FAILED:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!stderr.contains("FAILED worktree"));
    assert!(
        stdout.contains(&format!(
            "KEEP worktree {} recheck: refused: worktree was not made by the fleet",
            wt.display()
        )),
        "retire last-line reason must be shown as KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP branch wt-hand-made recheck: checked out in {}",
            wt.display()
        )),
        "branch of refused worktree must also be KEEP:\n{stdout}"
    );
    assert!(wt.exists() && branch_exists(&sb.main, "wt-hand-made"));
}

#[test]
fn dev_clean_child_reading_stdin_does_not_swallow_remaining_plan() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-stdin");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-stdin", wt.to_str().unwrap()],
    );
    make_cargo_target(&sb.main.join("target"), 8_192);
    let dead_lock = sb.lock_dir().join("stdin.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();

    // Stub drains stdin (`cat >/dev/null`) before retiring the worktree.
    let main = sb.main.display();
    sb.write_stub(
        "agent-fleet",
        &format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps) printf 'AGENT STATE\\n' ;;\n  retire)\n    cat >/dev/null\n    git -C \"{main}\" worktree remove \"$3\"\n    ;;\nesac\n"
        ),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(!wt.exists(), "worktree should be retired");
    assert!(
        !branch_exists(&sb.main, "wt-stdin"),
        "branch should be removed"
    );
    assert!(!sb.main.join("target").exists(), "target should be removed");
    assert!(!dead_lock.exists(), "dead lock should be removed");
    assert!(
        stdout.contains("Freed: 4/4 actions"),
        "all 4 planned actions must run even when a child reads stdin:\n{stdout}"
    );
}

#[test]
fn dev_clean_refuses_non_appbook_or_missing_origin_outside_test_root() {
    let sb = CleanSandbox::new();
    // Stub `id` so `real_user_home` is empty; HOME remains sandboxed in `sb.home` even when
    // APPBOOK_CLEAN_TEST_ROOT is unset, keeping the test safe and offline.
    sb.write_stub("id", "#!/bin/sh\nexit 1\n");

    make_cargo_target(&sb.main.join("target"), 8_192);
    run_git(&sb.main, &["branch", "br-merged-origin-guard"]);

    // 1. Origin slug `someone/other` -> REFUSED (exit 2) without test root.
    let other_origin = sb.root.join("someone/other.git");
    fs::create_dir_all(&other_origin).unwrap();
    run_git(&other_origin, &["init", "--bare", "-b", "main"]);
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            other_origin.to_str().unwrap(),
        ],
    );
    run_git(&sb.main, &["push", "-u", "origin", "main"]);

    let args = &["clean"][..];
    let out = sb.run_in(&sb.main, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(2),
        "non-appbook origin must exit 2 for {args:?}:\n{stdout}"
    );
    assert!(
        stdout.contains("REFUSED ") && stdout.contains("not an */appbook repository"),
        "non-appbook origin must print REFUSED with reason:\n{stdout}"
    );
    assert!(!stdout.contains("STALE ") && !stdout.contains("REMOVED "));
    assert!(sb.main.join("target").exists());
    assert!(branch_exists(&sb.main, "br-merged-origin-guard"));

    // 2. Origin ending in `my-appbook` (not `/appbook`) -> also REFUSED.
    let almost_origin = sb.root.join("someone/my-appbook.git");
    fs::create_dir_all(&almost_origin).unwrap();
    run_git(&almost_origin, &["init", "--bare", "-b", "main"]);
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            almost_origin.to_str().unwrap(),
        ],
    );
    let out_almost = sb.run_in(&sb.main, &["clean"], &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    assert_eq!(out_almost.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out_almost.stdout).contains("REFUSED "));

    // 3. Missing origin remote -> REFUSED (exit 2) without test root.
    run_git(&sb.main, &["remote", "remove", "origin"]);
    let args = &["clean"][..];
    let out = sb.run_in(&sb.main, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(2),
        "missing origin must exit 2 for {args:?}:\n{stdout}"
    );
    assert!(
        stdout.contains("REFUSED ") && stdout.contains("origin remote is missing or unreadable"),
        "missing origin must print REFUSED with reason:\n{stdout}"
    );
    assert!(sb.main.join("target").exists());
    assert!(branch_exists(&sb.main, "br-merged-origin-guard"));

    // 4. Valid APPBOOK_CLEAN_TEST_ROOT lifts the origin slug requirement.
    run_git(
        &sb.main,
        &["remote", "add", "origin", other_origin.to_str().unwrap()],
    );
    let out_sandbox = sb.run(&["clean"]);
    let stdout_sandbox = String::from_utf8_lossy(&out_sandbox.stdout);
    assert!(
        out_sandbox.status.success(),
        "valid APPBOOK_CLEAN_TEST_ROOT must lift origin guard:\n{stdout_sandbox}"
    );
    assert!(!stdout_sandbox.contains("REFUSED "));

    // 5. An */appbook origin passes without APPBOOK_CLEAN_TEST_ROOT.
    let appbook_origin = sb.root.join("org/appbook.git");
    fs::create_dir_all(&appbook_origin).unwrap();
    run_git(&appbook_origin, &["init", "--bare", "-b", "main"]);
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            appbook_origin.to_str().unwrap(),
        ],
    );
    run_git(&sb.main, &["push", "-u", "origin", "main"]);
    let out_ok = sb.run_in(&sb.main, &["clean"], &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    assert!(
        out_ok.status.success(),
        "*/appbook origin must be allowed:\n{stdout_ok}"
    );
    assert!(!stdout_ok.contains("REFUSED "));
}

#[test]
fn dev_clean_remote_ref_apply_deletes_only_planned_refs_and_keeps_tags() {
    let sb = CleanSandbox::new();

    // Create three remote-tracking refs:
    // - origin/gone-planned: deleted on origin before plan -> should be removed by apply.
    // - origin/gone-unplanned: deleted on origin AFTER plan, before apply -> must NOT be removed.
    // - origin/returned: deleted on origin before plan, recreated before apply -> must be KEPT.
    for name in ["gone-planned", "gone-unplanned", "returned"] {
        run_git(&sb.main, &["checkout", "-b", name]);
        fs::write(sb.main.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
        run_git(&sb.main, &["add", &format!("{name}.txt")]);
        run_git(&sb.main, &["commit", "-m", name]);
        run_git(&sb.main, &["push", "-u", "origin", name]);
        run_git(&sb.main, &["checkout", "main"]);
        run_git(&sb.main, &["branch", "-D", name]);
    }
    let returned_sha = run_git(&sb.origin, &["rev-parse", "refs/heads/returned"]);
    run_git(&sb.origin, &["branch", "-D", "gone-planned"]);
    run_git(&sb.origin, &["branch", "-D", "returned"]);

    // Local tag pointing at a commit held by nothing else + aggressive prune config.
    run_git(&sb.main, &["checkout", "-b", "tag-only-commit"]);
    fs::write(sb.main.join("tagged.txt"), "precious\n").unwrap();
    run_git(&sb.main, &["add", "tagged.txt"]);
    run_git(&sb.main, &["commit", "-m", "tagged commit"]);
    run_git(&sb.main, &["tag", "v-local-only"]);
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["branch", "-D", "tag-only-commit"]);

    run_git(&sb.main, &["config", "fetch.pruneTags", "true"]);
    run_git(&sb.main, &["config", "remote.origin.pruneTags", "true"]);
    run_git(&sb.main, &["config", "fetch.prune", "true"]);

    let ref_exists = |full_ref: &str| {
        Command::new("git")
            .current_dir(&sb.main)
            .args(["show-ref", "--verify", "--quiet", full_ref])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    // The aggressive prune configuration starts with every ref intact.
    assert!(ref_exists("refs/tags/v-local-only"));
    assert!(ref_exists("refs/remotes/origin/gone-planned"));
    assert!(ref_exists("refs/remotes/origin/gone-unplanned"));
    assert!(ref_exists("refs/remotes/origin/returned"));

    // Wrap git so that between plan's probe and apply's probe:
    // - `gone-unplanned` disappears on origin (must NOT be deleted since it was not planned)
    // - `returned` reappears on origin (must be KEPT on recheck)
    let real_git = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    let sentinel = sb.root.join("probe-seen");
    sb.write_stub(
        "git",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" remote prune origin --dry-run \"*)\n    if [ -f \"{sentinel}\" ]; then\n      {real_git} -C \"{origin}\" branch -D gone-unplanned >/dev/null 2>&1 || true\n      {real_git} -C \"{origin}\" branch returned {returned_sha} >/dev/null 2>&1 || true\n    else\n      : > \"{sentinel}\"\n    fi\n    ;;\nesac\nexec {real_git} \"$@\"\n",
            sentinel = sentinel.display(),
            origin = sb.origin.display(),
        ),
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "apply failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("STALE remote-ref origin/gone-planned"));
    assert!(stdout.contains("STALE remote-ref origin/returned"));
    assert!(!stdout.contains("STALE remote-ref origin/gone-unplanned"));
    assert!(stdout.contains("REMOVED remote-ref origin/gone-planned (0 B)"));
    assert!(
        stdout.contains("KEEP remote-ref origin/returned recheck: upstream ref returned"),
        "returned remote ref must be kept on recheck:\n{stdout}"
    );
    assert!(!ref_exists("refs/remotes/origin/gone-planned"));
    assert!(
        ref_exists("refs/remotes/origin/gone-unplanned"),
        "unplanned remote-tracking ref must not be deleted by apply"
    );
    assert!(
        ref_exists("refs/remotes/origin/returned"),
        "returned remote-tracking ref must remain"
    );
    assert!(
        ref_exists("refs/tags/v-local-only"),
        "local tag must NEVER be pruned even with fetch.pruneTags=true"
    );
}

#[test]
fn dev_clean_shared_targets_skip_any_git_checkout_up_to_cache_root() {
    let sb = CleanSandbox::new();
    let cache = sb.dot_cache();
    fs::create_dir_all(&cache).unwrap();

    // 1. Separate clone at ~/.cache/appbook-target-fix (not a registered worktree of sb.main)
    //    with a 9-day-old target/ containing a user note.
    let cache_clone = cache.join("appbook-target-fix");
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            cache_clone.to_str().unwrap(),
        ],
    );
    make_cargo_target(&cache_clone.join("target"), 8_192);
    fs::write(cache_clone.join("target/debug/note.txt"), b"keep my note").unwrap();
    age_tree(&cache_clone.join("target"), 9 * 86400);

    // 2. Non-git base containing a worktree-style checkout (`.git` file) with a 9-day-old target/.
    let nested_base = cache.join("appbook-target-parent");
    let other_wt = nested_base.join("other-wt");
    fs::create_dir_all(&other_wt).unwrap();
    fs::write(
        other_wt.join(".git"),
        "gitdir: /nonexistent/worktrees/other\n",
    )
    .unwrap();
    make_cargo_target(&other_wt.join("target"), 8_192);
    fs::write(other_wt.join("target/debug/keep.txt"), b"keep").unwrap();
    age_tree(&other_wt.join("target"), 9 * 86400);

    // 3. Fixed base ~/.cache/appbook/target where parent ~/.cache/appbook has a `.git` folder.
    let appbook_parent = cache.join("appbook");
    fs::create_dir_all(appbook_parent.join(".git")).unwrap();
    make_cargo_target(&appbook_parent.join("target"), 8_192);
    age_tree(&appbook_parent.join("target"), 9 * 86400);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} inside a git checkout",
            cache_clone.display()
        )),
        "cache clone base must be skipped with 'inside a git checkout':\n{stdout}"
    );
    assert!(stdout.contains(&format!(
        "LEAVE {} — appbook cache entry",
        cache_clone.display()
    )));
    assert!(
        stdout.contains(&format!(
            "KEEP {} inside a git checkout",
            other_wt.display()
        )),
        "nested .git-file checkout must be skipped with 'inside a git checkout':\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target inside a git checkout",
            appbook_parent.display()
        )),
        "base whose parent under cache has .git must be skipped:\n{stdout}"
    );
    assert!(
        !stdout.contains("STALE shared-target "),
        "no target inside any git checkout may be planned as shared-target:\n{stdout}"
    );
    assert!(cache_clone.join("target/debug/note.txt").exists());
    assert!(other_wt.join("target/debug/keep.txt").exists());
    assert!(appbook_parent.join("target").exists());
}

#[test]
fn dev_clean_retire_folder_gone_with_nonzero_exit_and_retire_deleting_branch() {
    // Subcase A: retire removes the folder, then fails with exit 1 and prints a last line.
    let sb_a = CleanSandbox::new();
    let wt_a = sb_a.root.join("wt-hub-err");
    run_git(
        &sb_a.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-hub-err",
            wt_a.to_str().unwrap(),
        ],
    );
    let main_a = sb_a.main.display();
    sb_a.write_stub(
        "agent-fleet",
        &format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps) printf 'AGENT STATE\\n' ;;\n  retire)\n    git -C \"{main_a}\" worktree remove \"$3\"\n    printf 'hub unreachable\\n' >&2\n    exit 1\n    ;;\nesac\n"
        ),
    );

    let out_a = sb_a.run(&["clean"]);
    let stdout_a = String::from_utf8_lossy(&out_a.stdout);
    assert!(out_a.status.success(), "subcase A failed:\n{stdout_a}");
    assert!(
        stdout_a.contains(&format!("REMOVED worktree {} (", wt_a.display()))
            && stdout_a.contains("retire said: hub unreachable"),
        "gone folder with non-zero retire must be REMOVED with 'retire said:':\n{stdout_a}"
    );
    assert!(!stdout_a.contains(&format!("KEEP worktree {}", wt_a.display())));
    assert!(stdout_a.contains("REMOVED branch wt-hub-err (0 B)"));
    assert!(stdout_a.contains("Freed: 2/2 actions"));
    assert!(
        !stdout_a.contains("0 B (0 bytes)"),
        "bytes of removed worktree must be counted:\n{stdout_a}"
    );
    assert!(!wt_a.exists() && !branch_exists(&sb_a.main, "wt-hub-err"));

    // Subcase B: retire removes the worktree AND also deletes its branch.
    let sb_b = CleanSandbox::new();
    let wt_b = sb_b.root.join("wt-drops-branch");
    run_git(
        &sb_b.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-drops-branch",
            wt_b.to_str().unwrap(),
        ],
    );
    let main_b = sb_b.main.display();
    sb_b.write_stub(
        "agent-fleet",
        &format!(
            "#!/bin/sh\ncase \"${{1:-}}\" in\n  ps) printf 'AGENT STATE\\n' ;;\n  retire)\n    git -C \"{main_b}\" worktree remove \"$3\"\n    git -C \"{main_b}\" branch -D wt-drops-branch >/dev/null 2>&1\n    ;;\nesac\n"
        ),
    );

    let out_b = sb_b.run(&["clean"]);
    let stdout_b = String::from_utf8_lossy(&out_b.stdout);
    assert!(out_b.status.success(), "subcase B failed:\n{stdout_b}");
    assert!(stdout_b.contains(&format!("REMOVED worktree {} (", wt_b.display())));
    assert!(
        stdout_b.contains("REMOVED branch wt-drops-branch (0 B) — already removed with worktree"),
        "planned branch deleted by retire in this run must count as done:\n{stdout_b}"
    );
    assert!(!stdout_b.contains("KEEP branch wt-drops-branch"));
    assert!(
        stdout_b.contains("Freed: 2/2 actions"),
        "both worktree and branch must count as done:\n{stdout_b}"
    );
    assert!(!wt_b.exists() && !branch_exists(&sb_b.main, "wt-drops-branch"));
}

#[test]
fn dev_clean_merge_proof_uses_full_refs_remotes_origin_main() {
    let sb = CleanSandbox::new();

    // Unmerged feature branch not on refs/remotes/origin/main.
    run_git(&sb.main, &["checkout", "-b", "feat-unmerged"]);
    fs::write(sb.main.join("feat.txt"), "unmerged work\n").unwrap();
    run_git(&sb.main, &["add", "feat.txt"]);
    run_git(&sb.main, &["commit", "-m", "unmerged feature"]);
    let feat_sha = run_git(&sb.main, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["checkout", "main"]);

    // Create a local branch literally called `origin/main` pointing at the unmerged commit.
    run_git(&sb.main, &["branch", "origin/main", &feat_sha]);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("KEEP branch feat-unmerged unmerged"),
        "local branch named origin/main must not fool merge-base:\n{stdout}"
    );
    assert!(!stdout.contains("STALE branch feat-unmerged"));
    assert!(branch_exists(&sb.main, "feat-unmerged"));

    // Existence check: removing refs/remotes/origin/main while local refs/heads/origin/main
    // remains must report `origin/main not found` (HAS_ORIGIN_MAIN=0).
    let no_main_origin = sb.root.join("no-main-origin.git");
    fs::create_dir_all(&no_main_origin).unwrap();
    run_git(&no_main_origin, &["init", "--bare", "-b", "other"]);
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            no_main_origin.to_str().unwrap(),
        ],
    );
    run_git(&sb.main, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let wt_check = sb.root.join("wt-no-origin-main");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-no-origin-main",
            wt_check.to_str().unwrap(),
        ],
    );
    let out2 = sb.run(&["clean"]);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "clean failed:\n{stdout2}");
    assert!(
        stdout2.contains(&format!("KEEP {} origin/main not found", wt_check.display())),
        "local branch origin/main must not satisfy refs/remotes/origin/main existence check:\n{stdout2}"
    );
    assert!(wt_check.exists());
}

#[test]
fn dev_clean_keeps_worktree_with_git_operation_in_progress() {
    let sb = CleanSandbox::new();

    // Create a worktree with a commit ahead of main and an uncommitted tracked change,
    // then start `git rebase --autostash -i main` stopped at a `break` before the first commit.
    // At the break, HEAD is detached on origin/main and `git status` is clean, while the
    // uncommitted change lives only in rebase-merge/autostash.
    let wt_rebase = sb.root.join("wt-rebase");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-rebase",
            wt_rebase.to_str().unwrap(),
        ],
    );
    fs::write(wt_rebase.join("feat.txt"), "committed\n").unwrap();
    run_git(&wt_rebase, &["add", "feat.txt"]);
    run_git(&wt_rebase, &["commit", "-m", "feat commit"]);
    fs::write(
        wt_rebase.join(".gitignore"),
        "target/\n# autostashed line\n",
    )
    .unwrap();

    let seq_editor = sb.root.join("seq-editor.sh");
    write_executable(
        &seq_editor,
        "#!/bin/sh\n{ printf 'break\\n'; cat \"$1\"; } > \"$1.new\" && mv \"$1.new\" \"$1\"\n",
    );
    let rebase_out = Command::new("git")
        .current_dir(&wt_rebase)
        .env("GIT_SEQUENCE_EDITOR", &seq_editor)
        .args(["rebase", "--autostash", "-i", "main"])
        .output()
        .unwrap();
    assert!(
        rebase_out.status.success(),
        "rebase --autostash -i failed:\n{}\n{}",
        String::from_utf8_lossy(&rebase_out.stdout),
        String::from_utf8_lossy(&rebase_out.stderr)
    );
    assert!(
        run_git(&wt_rebase, &["status", "--porcelain"]).is_empty(),
        "worktree should appear clean at rebase break"
    );

    // Also test a worktree with BISECT_LOG present.
    let wt_bisect = sb.root.join("wt-bisect");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "--detach",
            wt_bisect.to_str().unwrap(),
            "main",
        ],
    );
    let bisect_gd = run_git(&wt_bisect, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        Path::new(&bisect_gd).join("BISECT_LOG"),
        "git bisect start\n",
    )
    .unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} git operation in progress",
            wt_rebase.display()
        )),
        "worktree stopped in rebase --autostash must be KEPT:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} git operation in progress",
            wt_bisect.display()
        )),
        "worktree in bisect must be KEPT:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(wt_rebase.exists() && wt_bisect.exists());

    // Abort rebase and confirm the autostashed line is still intact.
    run_git(&wt_rebase, &["rebase", "--abort"]);
    assert!(fs::read_to_string(wt_rebase.join(".gitignore"))
        .unwrap()
        .contains("# autostashed line"));

    // Also confirm unreadable git dir is KEPT fail-closed.
    let wt_unreadable = sb.root.join("wt-unreadable-gd");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "--detach",
            wt_unreadable.to_str().unwrap(),
            "main",
        ],
    );
    let real_git = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    sb.write_stub(
        "git",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" --absolute-git-dir \"*) exit 1 ;;\n  *) exec {real_git} \"$@\" ;;\nesac\n"
        ),
    );
    let out2 = sb.run(&["clean"]);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "clean failed:\n{stdout2}");
    assert!(
        stdout2.contains(&format!(
            "KEEP {} git metadata unreadable",
            wt_unreadable.display()
        )),
        "unreadable worktree git dir must be KEPT:\n{stdout2}"
    );
    assert!(wt_unreadable.exists());
}

#[test]
fn dev_clean_remote_ref_plan_marks_unmerged_with_short_sha() {
    let sb = CleanSandbox::new();

    // 1. Unmerged stale remote-tracking ref.
    run_git(&sb.main, &["checkout", "-b", "unmerged-gone"]);
    fs::write(sb.main.join("unmerged.txt"), "unmerged\n").unwrap();
    run_git(&sb.main, &["add", "unmerged.txt"]);
    run_git(&sb.main, &["commit", "-m", "unmerged commit"]);
    let unmerged_short = run_git(&sb.main, &["rev-parse", "--short", "HEAD"]);
    run_git(&sb.main, &["push", "-u", "origin", "unmerged-gone"]);
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["branch", "-D", "unmerged-gone"]);
    run_git(&sb.origin, &["branch", "-D", "unmerged-gone"]);

    // 2. Merged stale remote-tracking ref (points at main).
    run_git(&sb.main, &["push", "origin", "HEAD:refs/heads/merged-gone"]);
    run_git(&sb.main, &["fetch", "origin"]);
    run_git(&sb.origin, &["branch", "-D", "merged-gone"]);

    let clean = sb.run(&["clean"]);
    let clean_out = String::from_utf8_lossy(&clean.stdout);
    assert!(clean.status.success(), "clean failed:\n{clean_out}");
    assert!(
        clean_out.contains(&format!(
            "STALE remote-ref origin/unmerged-gone — no longer exists on origin; unmerged, last seen at {unmerged_short} (0 B)"
        )),
        "unmerged remote ref plan must show short sha warning:\n{clean_out}"
    );
    assert!(
        clean_out
            .contains("STALE remote-ref origin/merged-gone — no longer exists on origin (0 B)"),
        "merged remote ref plan must not claim unmerged:\n{clean_out}"
    );
    assert!(clean_out.contains("REMOVED remote-ref origin/unmerged-gone (0 B)"));
    assert!(clean_out.contains("REMOVED remote-ref origin/merged-gone (0 B)"));
}

#[test]
fn dev_clean_fleet_sweep_keeps_unproven_remote_ref_but_manual_removes_it() {
    let sb = CleanSandbox::new();

    run_git(&sb.main, &["checkout", "-b", "unmerged-fleet-gone"]);
    fs::write(sb.main.join("unmerged-fleet.txt"), "unmerged\n").unwrap();
    run_git(&sb.main, &["add", "unmerged-fleet.txt"]);
    run_git(&sb.main, &["commit", "-m", "unmerged fleet commit"]);
    let unmerged_sha = run_git(&sb.main, &["rev-parse", "HEAD"]);
    run_git(&sb.main, &["push", "-u", "origin", "unmerged-fleet-gone"]);
    run_git(&sb.main, &["checkout", "main"]);
    run_git(&sb.main, &["branch", "-D", "unmerged-fleet-gone"]);
    run_git(&sb.origin, &["branch", "-D", "unmerged-fleet-gone"]);

    let has_remote_ref = || {
        Command::new("git")
            .current_dir(&sb.main)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                "refs/remotes/origin/unmerged-fleet-gone",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    assert!(has_remote_ref());
    for mode in ["daily", "pressure"] {
        let out = sb.run_in(&sb.main, &["clean"], &[("AGENT_FLEET_CLEAN", mode)], &[]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{mode} clean failed:\n{stdout}");
        assert!(
            stdout.contains(&format!(
                "KEEP remote-ref origin/unmerged-fleet-gone fleet sweep keeps ref not proven merged, last seen at {unmerged_sha}"
            )),
            "{mode} sweep must keep the unproven ref and name its sha:\n{stdout}"
        );
        assert!(
            !stdout.contains("REMOVED remote-ref origin/unmerged-fleet-gone"),
            "{mode} sweep must not remove the unproven ref:\n{stdout}"
        );
        assert!(has_remote_ref(), "{mode} sweep removed the ref");
    }

    let manual = sb.run(&["clean"]);
    let manual_out = String::from_utf8_lossy(&manual.stdout);
    assert!(
        manual.status.success(),
        "manual clean failed:\n{manual_out}"
    );
    assert!(
        manual_out.contains("STALE remote-ref origin/unmerged-fleet-gone — no longer exists on origin; unmerged, last seen at"),
        "manual run must still plan the unproven ref:\n{manual_out}"
    );
    assert!(manual_out.contains("REMOVED remote-ref origin/unmerged-fleet-gone (0 B)"));
    assert!(!has_remote_ref(), "manual run must remove the ref");
}

#[test]
fn dev_clean_forces_c_locale_and_unsets_language() {
    let sb = CleanSandbox::new();

    run_git(&sb.main, &["push", "origin", "HEAD:refs/heads/gone-locale"]);
    run_git(&sb.main, &["fetch", "origin"]);
    run_git(&sb.origin, &["branch", "-D", "gone-locale"]);

    // Stub git to emit localized German output if LC_ALL != C or LANGUAGE is still set.
    let real_git = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    sb.write_stub(
        "git",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" remote prune origin --dry-run \"*)\n    if [ \"${{LC_ALL:-}}\" != \"C\" ] || [ -n \"${{LANGUAGE:-}}\" ]; then\n      printf 'Pruning origin\\n * [wuerde veralteten Branch entfernen] origin/gone-locale\\n'\n      exit 0\n    fi\n    ;;\nesac\nexec {real_git} \"$@\"\n"
        ),
    );

    let out = sb.run_in(
        &sb.main,
        &["clean"],
        &[("LC_ALL", "de_DE.UTF-8"), ("LANGUAGE", "de")],
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("REMOVED remote-ref origin/gone-locale (0 B)"),
        "script must export LC_ALL=C and unset LANGUAGE so git output is English:\n{stdout}"
    );
}

#[test]
fn dev_clean_cleans_merged_branch_sharing_name_with_tag() {
    let sb = CleanSandbox::new();

    run_git(&sb.main, &["branch", "same", "main"]);
    run_git(&sb.main, &["tag", "same", "main"]);

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains("STALE branch same — tip is on origin/main"),
        "merged branch sharing name with a tag must use clean branch name, not heads/same:\n{stdout}"
    );
    assert!(stdout.contains("REMOVED branch same (0 B)"));
    assert!(!branch_exists(&sb.main, "same"));

    let tag_still_exists = Command::new("git")
        .current_dir(&sb.main)
        .args(["show-ref", "--verify", "--quiet", "refs/tags/same"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(tag_still_exists, "tag `same` must remain intact");
}

#[test]
fn dev_clean_origin_refusal_prints_slug_only_never_credentials() {
    let sb = CleanSandbox::new();
    sb.write_stub("id", "#!/bin/sh\nexit 1\n");

    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            "https://alice:s3cr3t-token@github.com/someone/other.git",
        ],
    );

    let args = &["clean"][..];
    let out = sb.run_in(&sb.main, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stdout.contains("REFUSED ") && stdout.contains("origin remote (someone/other)"),
        "refusal must print only the slug:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for leaked in ["alice", "s3cr3t-token", "github.com", "https://"] {
        assert!(
            !stdout.contains(leaked) && !stderr.contains(leaked),
            "refusal leaked {leaked:?}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

#[test]
fn dev_clean_keeps_worktree_containing_another_registered_worktree() {
    let sb = CleanSandbox::new();

    // Clean, merged outer worktree with an ignored target/ holding a locked inner worktree
    // that has uncommitted work.
    let outer = sb.root.join("outer");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-outer", outer.to_str().unwrap()],
    );
    make_cargo_target(&outer.join("target"), 8_192);

    let inner = outer.join("target/fix");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-inner", inner.to_str().unwrap()],
    );
    run_git(&sb.main, &["worktree", "lock", inner.to_str().unwrap()]);
    fs::write(inner.join("notes.txt"), "precious uncommitted work\n").unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} contains another registered worktree",
            outer.display()
        )),
        "outer worktree containing a registered worktree must be KEPT:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("KEEP {} worktree locked", inner.display())),
        "inner locked worktree must be KEPT:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(!stdout.contains("STALE branch wt-outer"));
    assert!(outer.exists());
    assert!(inner.join("notes.txt").exists());
    assert!(branch_exists(&sb.main, "wt-outer"));
}

#[test]
fn dev_clean_keeps_active_processes_with_non_ascii_paths_and_unset_locale() {
    let sb = CleanSandbox::with_prefix("appbook-ä-");

    make_cargo_target(&sb.main.join("target"), 8_192);
    let wt_busy = sb.root.join("wt-merged-ä");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-merged-busy",
            wt_busy.to_str().unwrap(),
        ],
    );

    // Process with cwd inside the merged worktree (non-ASCII path).
    let _cwd_guard = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .current_dir(&wt_busy)
            .spawn()
            .expect("failed to spawn sleep in non-ASCII worktree"),
    );

    // Cargo process naming the main checkout (non-ASCII path) in its arguments;
    // cwd is sb.root (outside sb.main), so only ps args protect main/target.
    let _cargo_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args([
                "-c",
                "sleep 60; :",
                "cargo",
                "--manifest-path",
                sb.main.join("Cargo.toml").to_str().unwrap(),
            ])
            .current_dir(&sb.root)
            .spawn()
            .expect("failed to spawn cargo arg guard"),
    );

    let out = sb.run_in(&sb.main, &["clean"], &[], &["LC_ALL", "LANG", "LANGUAGE"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "clean failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(&format!("KEEP {} active process ", wt_busy.display())),
        "worktree with cwd process on non-ASCII path must stay:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target running cargo/rustc pid ",
            sb.main.display()
        )),
        "main/target named in cargo args on non-ASCII path must stay:\n{stdout}"
    );
    assert!(wt_busy.exists(), "busy non-ASCII worktree was removed");
    assert!(
        sb.main.join("target").exists(),
        "main/target on non-ASCII path was removed while cargo ran"
    );

    // On Linux, also verify the simulated Darwin/lsof path with LC_ALL and LANG unset.
    #[cfg(target_os = "linux")]
    {
        let real_lsof = String::from_utf8_lossy(
            &Command::new("sh")
                .args(["-c", "command -v lsof"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
        sb.write_stub(
            "lsof",
            &format!(
                "#!/bin/sh\nexec {real_lsof} \"$@\" -p {},{}\n",
                _cwd_guard.0.id(),
                _cargo_guard.0.id()
            ),
        );
        let out_darwin = sb.run_in(&sb.main, &["clean"], &[], &["LC_ALL", "LANG", "LANGUAGE"]);
        let stdout_darwin = String::from_utf8_lossy(&out_darwin.stdout);
        assert!(
            out_darwin.status.success(),
            "Darwin clean failed:\n{stdout_darwin}"
        );
        assert!(
            stdout_darwin.contains(&format!("KEEP {} active process ", wt_busy.display())),
            "Darwin/lsof must keep non-ASCII worktree with active cwd:\n{stdout_darwin}"
        );
        assert!(
            stdout_darwin.contains(&format!(
                "KEEP {}/target running cargo/rustc pid ",
                sb.main.display()
            )),
            "Darwin/ps must keep non-ASCII main/target with cargo args:\n{stdout_darwin}"
        );
        assert!(wt_busy.exists() && sb.main.join("target").exists());
        fs::remove_file(sb.stub_bin.join("uname")).unwrap();
        fs::remove_file(sb.stub_bin.join("lsof")).unwrap();
    }

    // Fail-closed when no UTF-8 locale is available: PS_OK=0 and lsof is not OK.
    let sb_noloc = CleanSandbox::new();
    make_cargo_target(&sb_noloc.main.join("target"), 8_192);
    let wt_idle = sb_noloc.root.join("wt-idle-noloc");
    run_git(
        &sb_noloc.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-idle-noloc",
            wt_idle.to_str().unwrap(),
        ],
    );
    sb_noloc.write_stub("locale", "#!/bin/sh\nprintf 'ANSI_X3.4-1968\\n'\n");
    let out_noloc = sb_noloc.run(&["clean"]);
    let stdout_noloc = String::from_utf8_lossy(&out_noloc.stdout);
    assert!(out_noloc.status.success(), "clean failed:\n{stdout_noloc}");
    assert!(
        stdout_noloc.contains(&format!(
            "KEEP {} process table unreadable",
            wt_idle.display()
        )),
        "missing UTF-8 locale must fail closed with PS_OK=0:\n{stdout_noloc}"
    );
    assert!(
        stdout_noloc.contains(&format!(
            "KEEP {}/target process table unreadable",
            sb_noloc.main.display()
        )),
        "missing UTF-8 locale must keep target/:\n{stdout_noloc}"
    );
    assert!(wt_idle.exists() && sb_noloc.main.join("target").exists());
}

#[test]
fn dev_clean_keeps_worktree_containing_separate_git_clone() {
    let sb = CleanSandbox::new();

    // Ignore book/ just like this repository does.
    fs::write(sb.main.join(".gitignore"), "target/\nbook/\n").unwrap();
    run_git(&sb.main, &["add", ".gitignore"]);
    run_git(&sb.main, &["commit", "-m", "ignore book"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // Clean, merged worktree with a separate git clone (not a registered worktree)
    // inside its ignored book/ folder, holding uncommitted work.
    let outer = sb.root.join("outc");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-outc", outer.to_str().unwrap()],
    );
    let clone = outer.join("book/clone");
    fs::create_dir_all(outer.join("book")).unwrap();
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    fs::write(clone.join("notes.txt"), "uncommitted in nested clone\n").unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} contains another git checkout",
            outer.display()
        )),
        "merged worktree containing a separate clone must be KEPT:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(outer.exists());
    assert!(clone.join("notes.txt").exists());
    assert!(branch_exists(&sb.main, "wt-outc"));

    // If `find` fails while scanning candidate contents, fail closed with "contents unreadable".
    let wt_unreadable = sb.root.join("outc-find-err");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-outc-find-err",
            wt_unreadable.to_str().unwrap(),
        ],
    );
    let real_find = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v find"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    sb.write_stub(
        "find",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" -mindepth 2 \"*) exit 1 ;;\n  *) exec {real_find} \"$@\" ;;\nesac\n"
        ),
    );
    let out2 = sb.run(&["clean"]);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "clean failed:\n{stdout2}");
    assert!(
        stdout2.contains(&format!(
            "KEEP {} contents unreadable",
            wt_unreadable.display()
        )),
        "failing find must fail closed with 'contents unreadable':\n{stdout2}"
    );
    assert!(wt_unreadable.exists());
}

#[test]
fn dev_clean_keeps_worktree_containing_bare_repository() {
    let sb = CleanSandbox::new();

    fs::write(sb.main.join(".gitignore"), "target/\nbook/\n").unwrap();
    run_git(&sb.main, &["add", ".gitignore"]);
    run_git(&sb.main, &["commit", "-m", "ignore book"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // Clean, merged worktree with a bare repository (no .git entry) inside ignored book/.
    let outer = sb.root.join("out-bare");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-out-bare",
            outer.to_str().unwrap(),
        ],
    );
    let bare = outer.join("book/backup.git");
    fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "--bare", "-b", "main"]);
    assert!(!bare.join(".git").exists());
    assert!(
        run_git(&outer, &["status", "--porcelain"]).is_empty(),
        "outer worktree should look clean"
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} contains another git checkout",
            outer.display()
        )),
        "merged worktree containing a bare repository must be KEPT:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(outer.exists());
    assert!(bare.join("HEAD").exists());
    assert!(branch_exists(&sb.main, "wt-out-bare"));
}

#[test]
fn dev_clean_keeps_worktree_containing_bare_repository_with_dangling_head_symlink() {
    let sb = CleanSandbox::new();

    fs::write(sb.main.join(".gitignore"), "target/\nbook/\n").unwrap();
    run_git(&sb.main, &["add", ".gitignore"]);
    run_git(&sb.main, &["commit", "-m", "ignore book"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    let outer = sb.root.join("out-bare-head-link");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-out-bare-head-link",
            outer.to_str().unwrap(),
        ],
    );
    let bare = outer.join("book/backup.git");
    fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "--bare", "-b", "main"]);
    fs::remove_file(bare.join("HEAD")).unwrap();
    symlink("missing-ref", bare.join("HEAD")).unwrap();
    assert!(
        run_git(&outer, &["status", "--porcelain"]).is_empty(),
        "outer worktree should look clean"
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} contains another git checkout",
            outer.display()
        )),
        "a bare repository whose HEAD is a dangling symlink must be seen:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(outer.exists());
    assert!(bare.join("HEAD").symlink_metadata().is_ok());
    assert!(branch_exists(&sb.main, "wt-out-bare-head-link"));
}

#[test]
fn dev_clean_keeps_worktree_when_nested_scan_line_is_split() {
    let sb = CleanSandbox::new();

    fs::write(sb.main.join(".gitignore"), "target/\nbook/\n").unwrap();
    run_git(&sb.main, &["add", ".gitignore"]);
    run_git(&sb.main, &["commit", "-m", "ignore book"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    let outer = sb.root.join("out-bare-newline");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-out-bare-newline",
            outer.to_str().unwrap(),
        ],
    );
    let bare = outer.join("book/line\nbreak.git");
    fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "--bare", "-b", "main"]);
    assert!(
        run_git(&outer, &["status", "--porcelain"]).is_empty(),
        "outer worktree should look clean"
    );

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!("KEEP {} contents unreadable", outer.display())),
        "a scan line outside the worktree path must fail closed:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(outer.exists());
    assert!(bare.join("HEAD").exists());
    assert!(branch_exists(&sb.main, "wt-out-bare-newline"));
}

#[test]
fn dev_clean_keeps_symlinked_worktree_containing_nested_checkout() {
    let sb = CleanSandbox::new();

    fs::write(sb.main.join(".gitignore"), "target/\nbook/\n").unwrap();
    run_git(&sb.main, &["add", ".gitignore"]);
    run_git(&sb.main, &["commit", "-m", "ignore book"]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // Registered worktree whose registered path is a symlink to the real folder.
    let wt_link = sb.root.join("wt-sym-link");
    let wt_real = sb.root.join("wt-sym-real");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-sym-link",
            wt_link.to_str().unwrap(),
        ],
    );
    fs::rename(&wt_link, &wt_real).unwrap();
    symlink(&wt_real, &wt_link).unwrap();

    let nested = wt_link.join("book/nested-clone");
    fs::create_dir_all(wt_link.join("book")).unwrap();
    run_git(
        &sb.root,
        &[
            "clone",
            sb.origin.to_str().unwrap(),
            nested.to_str().unwrap(),
        ],
    );
    fs::write(nested.join("notes.txt"), "uncommitted in symlinked wt\n").unwrap();

    let out = sb.run(&["clean"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!(
            "KEEP {} contains another git checkout",
            wt_link.display()
        )),
        "symlinked worktree containing a nested checkout must be KEPT:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(wt_link.exists());
    assert!(wt_real.join("book/nested-clone/notes.txt").exists());
    assert!(branch_exists(&sb.main, "wt-sym-link"));
}

#[test]
fn dev_clean_ps_ww_keeps_target_when_columns_is_exported() {
    let sb = CleanSandbox::new();
    make_cargo_target(&sb.main.join("target"), 8_192);

    // Build a cargo command whose --manifest-path lies well past column 80,
    // with cwd outside main so only full-width ps args protect main/target.
    let padding = "x".repeat(90);
    let manifest = sb.main.join("Cargo.toml");
    let _cargo_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args([
                "-c",
                "sleep 60; :",
                "cargo",
                "--config",
                &format!("build.jobs=1,{padding}"),
                "--manifest-path",
                manifest.to_str().unwrap(),
            ])
            .current_dir(&sb.root)
            .spawn()
            .expect("failed to spawn long-argv cargo guard"),
    );

    let real_ps = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v ps"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    // 1. Test `unset COLUMNS` alone: simulate a ps that truncates to 80 cols if COLUMNS is set
    //    even when -ww is passed.
    sb.write_stub(
        "ps",
        &format!(
            "#!/bin/sh\nif [ -n \"${{COLUMNS:-}}\" ]; then\n  {real_ps} \"$@\" | awk '{{ print substr($0, 1, 80) }}'\n  exit 0\nfi\nexec {real_ps} \"$@\"\n"
        ),
    );
    let out_cols = sb.run_in(&sb.main, &["clean"], &[("COLUMNS", "80")], &[]);
    let stdout_cols = String::from_utf8_lossy(&out_cols.stdout);
    assert!(out_cols.status.success(), "clean failed:\n{stdout_cols}");
    assert!(
        stdout_cols.contains(&format!(
            "KEEP {}/target running cargo/rustc pid ",
            sb.main.display()
        )),
        "COLUMNS=80 must be unset before ps so long cargo args are not truncated:\n{stdout_cols}"
    );
    assert!(
        sb.main.join("target").exists(),
        "main/target was removed when COLUMNS=80 was exported"
    );

    // 2. Test `ps -ww` alone: with COLUMNS removed, simulate a ps that truncates to 80 cols
    //    unless -ww is passed to `ps -A`.
    sb.write_stub(
        "ps",
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" -A \"*)\n    case \" $* \" in\n      *\" -ww \"*) exec {real_ps} \"$@\" ;;\n      *) {real_ps} \"$@\" | awk '{{ print substr($0, 1, 80) }}'; exit 0 ;;\n    esac\n    ;;\n  *) exec {real_ps} \"$@\" ;;\nesac\n"
        ),
    );
    let out_ww = sb.run_in(&sb.main, &["clean"], &[], &["COLUMNS"]);
    let stdout_ww = String::from_utf8_lossy(&out_ww.stdout);
    assert!(out_ww.status.success(), "clean failed:\n{stdout_ww}");
    assert!(
        stdout_ww.contains(&format!(
            "KEEP {}/target running cargo/rustc pid ",
            sb.main.display()
        )),
        "ps must pass -ww so long cargo args are not truncated without COLUMNS:\n{stdout_ww}"
    );
    assert!(
        sb.main.join("target").exists(),
        "main/target was removed when ps required -ww"
    );
}

#[test]
fn dev_clean_ignores_git_dir_and_git_work_tree_env_vars() {
    let sb = CleanSandbox::new();

    // Second completely clean repository.
    let other_repo = sb.root.join("other-clean-repo");
    fs::create_dir_all(&other_repo).unwrap();
    run_git(&other_repo, &["init", "-b", "main"]);
    run_git(&other_repo, &["config", "user.email", "test@example.com"]);
    run_git(&other_repo, &["config", "user.name", "Test User"]);
    fs::write(other_repo.join("README.md"), "clean\n").unwrap();
    run_git(&other_repo, &["add", "README.md"]);
    run_git(&other_repo, &["commit", "-m", "clean init"]);

    // Merged worktree in sb.main with an uncommitted file.
    let wt_dirty = sb.root.join("wt-hook-dirty");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-hook-dirty",
            wt_dirty.to_str().unwrap(),
        ],
    );
    fs::write(wt_dirty.join("unsaved.txt"), "do not lose me\n").unwrap();

    let other_git_dir = other_repo.join(".git");
    let out = sb.run_in(
        &sb.main,
        &["clean"],
        &[
            ("GIT_DIR", other_git_dir.to_str().unwrap()),
            ("GIT_WORK_TREE", other_repo.to_str().unwrap()),
        ],
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "clean failed:\n{stdout}");
    assert!(
        stdout.contains(&format!("KEEP {} 1 uncommitted file", wt_dirty.display())),
        "GIT_DIR/GIT_WORK_TREE must be unset so dirty worktree is seen:\n{stdout}"
    );
    assert!(!stdout.contains("STALE worktree "));
    assert!(wt_dirty.join("unsaved.txt").exists());
}

#[test]
fn dev_ls_lists_only_orphaned_leftovers_and_deletes_nothing() {
    let sb = CleanSandbox::new();

    let old_chrome = sb.chrome_cache().join("131.0.6778.87");
    let pinned_chrome = sb.chrome_cache().join("156.0.8078.4");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::create_dir_all(&pinned_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), b"old").unwrap();
    fs::write(pinned_chrome.join("chrome"), b"pinned").unwrap();

    let dead_lock = sb.lock_dir().join("stale.lock");
    let live_lock = sb.lock_dir().join("active.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::create_dir_all(&live_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    fs::write(live_lock.join("pid"), format!("{}\n", std::process::id())).unwrap();

    let tmp_root = sb.tmp_root();
    let old_profile = tmp_root.join("appbook-chrome-1000001");
    let young_profile = tmp_root.join("appbook-chrome-1000002");
    fs::create_dir_all(&old_profile).unwrap();
    fs::create_dir_all(&young_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    fs::write(young_profile.join("Local State"), b"young").unwrap();
    age_tree(&old_profile, 2 * 86400);

    let shared = sb.dot_cache().join("appbook-target");
    make_cargo_target(&shared, 128);
    age_tree(&shared, 8 * 86400);
    make_cargo_target(&sb.main.join("target"), 128);

    let out = sb.run(&["ls"]);
    assert!(
        out.status.success(),
        "dev ls failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        let (bytes, name) = line.split_once(' ').expect("left line lacks a size field");
        assert!(bytes == "-" || bytes.bytes().all(|b| b.is_ascii_digit()));
        assert!(
            name.starts_with('/'),
            "left line has no absolute path: {line}"
        );
    }
    assert!(stdout.contains(&format!(" {}", old_chrome.display())));
    assert!(stdout.contains(&format!(" {}", dead_lock.display())));
    assert!(stdout.contains(&format!(" {}", old_profile.display())));
    assert!(stdout.contains(&format!(" {}", shared.display())));
    assert!(!stdout.contains(&pinned_chrome.display().to_string()));
    assert!(!stdout.contains(&live_lock.display().to_string()));
    assert!(!stdout.contains(&young_profile.display().to_string()));
    assert!(!stdout.contains(&sb.main.join("target").display().to_string()));
    assert!(old_chrome.exists() && dead_lock.exists() && old_profile.exists() && shared.exists());

    let before = sb.run(&["ls"]);
    assert!(before.status.success());
    assert_eq!(before.stdout, out.stdout);

    let clean = sb.run(&["clean"]);
    assert!(
        clean.status.success(),
        "clean failed:\n{}",
        String::from_utf8_lossy(&clean.stdout)
    );
    let after = sb.run(&["ls"]);
    assert!(after.status.success());
    assert!(
        after.stdout.is_empty(),
        "leftovers after clean:\n{}",
        String::from_utf8_lossy(&after.stdout)
    );
}

#[test]
fn dev_ls_fails_when_it_cannot_prove_process_ownership() {
    let sb = CleanSandbox::new();
    let old_profile = sb.tmp_root().join("appbook-chrome-1000001");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);
    sb.write_stub("ps", "#!/bin/sh\nexit 1\n");

    let out = sb.run(&["ls"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot prove leftovers"));
    assert!(old_profile.exists());
}

#[test]
fn dev_ls_refusal_is_stderr_only() {
    let sb = CleanSandbox::new();

    let out = sb.run_in(&sb.main, &["ls"], &[("XDG_CACHE_HOME", "/tmp")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        out.stdout.is_empty(),
        "ls refusal must leave stdout empty: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to list leftovers"),
        "ls refusal must explain itself on stderr:\n{stderr}"
    );
}

#[test]
fn dev_ls_rejects_non_appbook_origin_on_stderr_only() {
    let sb = CleanSandbox::new();
    // Keep HOME sandboxed while lifting APPBOOK_CLEAN_TEST_ROOT: with `id` unavailable,
    // real_user_home is empty and the HOME equality check is skipped.
    sb.write_stub("id", "#!/bin/sh\nexit 1\n");

    let other_origin = sb.root.join("someone/other.git");
    fs::create_dir_all(&other_origin).unwrap();
    run_git(&other_origin, &["init", "--bare", "-b", "main"]);
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            other_origin.to_str().unwrap(),
        ],
    );

    let out = sb.run_in(&sb.main, &["ls"], &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        out.stdout.is_empty(),
        "ls origin refusal must leave stdout empty: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to list leftovers")
            && stderr.contains("not an */appbook repository"),
        "ls origin refusal must explain itself on stderr:\n{stderr}"
    );
}

#[test]
fn dev_ls_checks_all_arguments() {
    let sb = CleanSandbox::new();

    let out = sb.run(&["ls", "", "--bogus"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown option for ls:"),
        "ls must reject an empty first argument before looking at later ones:\n{stderr}"
    );
}

#[test]
fn dev_ls_names_missing_worktree_that_hides_chrome_pins() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-missing");
    run_git(
        &sb.main,
        &["worktree", "add", "--detach", wt.to_str().unwrap()],
    );
    fs::remove_dir_all(&wt).unwrap();
    fs::create_dir_all(sb.chrome_cache()).unwrap();

    let out = sb.run(&["ls"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("pinned Chrome version unknown"),
        "missing worktree must still fail closed:\n{stderr}"
    );
    assert!(
        stderr.contains(&wt.display().to_string()),
        "failure must name the missing worktree:\n{stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn dev_ls_fails_when_cargo_env_unreadable_and_shared_target_exists() {
    let Some(unreadable_pid) = live_pid_with_unreadable_environ() else {
        return;
    };
    let sb = CleanSandbox::new();
    let shared = sb.dot_cache().join("appbook-target");
    make_cargo_target(&shared, 128);
    age_tree(&shared, 8 * 86400);

    let sleeper = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn cwd witness"),
    );
    let sleep_pid = sleeper.0.id();
    sb.write_stub(
        "ps",
        &format!(
            "#!/bin/sh\nprintf '{unreadable_pid} 0 00:01 cargo\\n'\nprintf '{sleep_pid} 1 00:01 sleep 60\\n'\n"
        ),
    );

    let out = sb.run(&["ls"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cargo target environments unreadable"),
        "ls must fail closed on unreadable cargo environments:\n{stderr}"
    );
    assert!(shared.exists());
}
