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

const ALL_APPBOOK_CLEAN_ENV_VARS: &[&str] = &[
    "APPBOOK_REPO_ROOT",
    "APPBOOK_CHROME_CACHE_DIR",
    "APPBOOK_LOCK_DIR",
    "APPBOOK_TMP_ROOT",
    "APPBOOK_GATE_TMP",
    "APPBOOK_SHARED_TARGET_DIRS",
    "APPBOOK_WORKTREES_DIR",
    "APPBOOK_GHOST_MIN_AGE",
    "APPBOOK_TMP_MIN_AGE",
    "APPBOOK_SHARED_TARGET_MIN_AGE",
    "APPBOOK_CACHE_ITEM_MIN_AGE",
    "APPBOOK_GATE_TMP_MIN_AGE",
    "APPBOOK_CLEAN_NO_PROCFS",
];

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

struct CleanSandbox {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    main: PathBuf,
    home: PathBuf,
    stub_bin: PathBuf,
    chrome_cache: PathBuf,
    lock_dir: PathBuf,
}

impl CleanSandbox {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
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
        let chrome_cache = root.join("chrome-cache");
        let lock_dir = root.join("locks");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&stub_bin).unwrap();
        fs::create_dir_all(&chrome_cache).unwrap();
        fs::create_dir_all(&lock_dir).unwrap();
        write_executable(&stub_bin.join("gh"), "#!/bin/sh\nexit 0\n");
        write_executable(&stub_bin.join("agent-fleet"), "#!/bin/sh\nexit 0\n");

        Self {
            _tmp: tmp,
            root,
            origin,
            main,
            home,
            stub_bin,
            chrome_cache,
            lock_dir,
        }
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

    fn tmp_root(&self) -> PathBuf {
        self.home.join("tmp-root")
    }

    fn gate_tmp(&self) -> PathBuf {
        self.home.join("gate-tmp")
    }

    fn shared_targets(&self) -> PathBuf {
        self.home.join("shared-targets")
    }

    fn worktrees_dir(&self) -> PathBuf {
        self.home.join("worktrees")
    }

    fn cache_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Caches")
        } else {
            self.home.join(".cache")
        }
    }

    fn path_env(&self) -> String {
        let base_path = std::env::var("PATH").unwrap_or_default();
        format!("{}:{base_path}", self.stub_bin.display())
    }

    fn clear_clean_env(cmd: &mut Command) {
        for key in ALL_APPBOOK_CLEAN_ENV_VARS {
            cmd.env_remove(key);
        }
        cmd.env_remove("XDG_CACHE_HOME");
    }

    fn apply_sandbox_env(&self, cmd: &mut Command) {
        Self::clear_clean_env(cmd);
        cmd.env("PATH", self.path_env())
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("APPBOOK_CHROME_CACHE_DIR", &self.chrome_cache)
            .env("APPBOOK_LOCK_DIR", &self.lock_dir)
            .env("APPBOOK_TMP_ROOT", self.tmp_root())
            .env("APPBOOK_GATE_TMP", self.gate_tmp())
            .env("APPBOOK_SHARED_TARGET_DIRS", self.shared_targets())
            .env("APPBOOK_WORKTREES_DIR", self.worktrees_dir());
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.main, args, &[], &[])
    }

    fn run_with_env(
        &self,
        args: &[&str],
        extra_env: &[(&str, &str)],
        remove_env: &[&str],
    ) -> Output {
        self.run_in(&self.main, args, extra_env, remove_env)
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
        cmd.output().expect("failed to execute ./dev")
    }

    fn run_in_bare_env(&self, cwd: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        Self::assert_outside_real_repo(cwd);
        let mut cmd = Command::new(repo_dev_script());
        cmd.current_dir(cwd).args(args);
        Self::clear_clean_env(&mut cmd);
        cmd.env("PATH", self.path_env()).env("HOME", &self.home);
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.output().expect("failed to execute ./dev")
    }

    #[cfg(target_os = "linux")]
    fn run_pty(&self, answer: &str, mutation: &str) -> Output {
        Self::assert_outside_real_repo(&self.main);
        let expect_script = r#"
set timeout 20
spawn -noecho $env(TEST_DEV) clean
expect "Apply "
exec sh -c $env(TEST_MUTATION)
if {$env(TEST_ANSWER) eq "yes"} { send "yes\r" } else { send "\r" }
expect eof
catch wait result
exit [lindex $result 3]
"#;
        let mut cmd = Command::new("expect");
        cmd.current_dir(&self.main).args(["-c", expect_script]);
        self.apply_sandbox_env(&mut cmd);
        cmd.env("TEST_DEV", repo_dev_script())
            .env("TEST_ANSWER", answer)
            .env("TEST_MUTATION", mutation);
        cmd.output().expect("failed to execute ./dev in a pty")
    }
}

#[cfg(target_os = "linux")]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(target_os = "linux")]
fn command_exists(name: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {name} >/dev/null 2>&1")])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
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

    let out_no_args = sb.run_in_bare_env(&non_git, &[], &[]);
    assert!(out_no_args.status.success());
    let text = String::from_utf8_lossy(&out_no_args.stdout);
    assert!(text.contains("./dev clean [--yes]"), "got: {text}");
    assert!(text.contains("./dev help"), "got: {text}");

    let out_help = sb.run_in_bare_env(&non_git, &["help"], &[]);
    assert!(out_help.status.success());
    assert_eq!(out_no_args.stdout, out_help.stdout);

    let out_bad = sb.run_in_bare_env(&non_git, &["does-not-exist"], &[]);
    assert_eq!(out_bad.status.code(), Some(2));
}

#[test]
fn dev_clean_never_falls_back_to_script_repo_and_accepts_explicit_repo_root() {
    let sb = CleanSandbox::new();
    let non_git = sb.root.join("not-a-repo");
    fs::create_dir_all(&non_git).unwrap();

    // Create a stale target in the throwaway repo to verify APPBOOK_REPO_ROOT works.
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), b"build").unwrap();

    // Outside any git repository without APPBOOK_REPO_ROOT: both dry run and --yes must refuse
    // and never fall back to the script's own repository.
    for args in [&["clean"][..], &["clean", "--yes"][..]] {
        let out = sb.run_in_bare_env(&non_git, args, &[]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "expected failure outside git repo for {args:?}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stderr.contains("not inside a git repository"),
            "missing clear error for {args:?}:\nstderr:\n{stderr}"
        );
        assert!(
            !stdout.contains("STALE ") && !stdout.contains("REMOVED "),
            "must not plan or remove from script's own repo:\n{stdout}"
        );
    }

    // Explicit APPBOOK_REPO_ROOT pointing to a non-git directory must also fail.
    let bad_explicit = sb.run_in(
        &non_git,
        &["clean", "--yes"],
        &[("APPBOOK_REPO_ROOT", non_git.to_str().unwrap())],
        &[],
    );
    assert!(!bad_explicit.status.success());
    assert!(
        String::from_utf8_lossy(&bad_explicit.stderr).contains("not inside a git repository"),
        "expected invalid APPBOOK_REPO_ROOT error"
    );

    // Explicit APPBOOK_REPO_ROOT pointing to the throwaway repo works from outside the repo.
    let explicit = sb.run_in(
        &non_git,
        &["clean", "--yes"],
        &[("APPBOOK_REPO_ROOT", sb.main.to_str().unwrap())],
        &[],
    );
    let explicit_out = String::from_utf8_lossy(&explicit.stdout);
    let explicit_err = String::from_utf8_lossy(&explicit.stderr);
    assert!(
        explicit.status.success(),
        "explicit APPBOOK_REPO_ROOT failed:\nstdout:\n{explicit_out}\nstderr:\n{explicit_err}"
    );
    assert!(
        !sb.main.join("target").exists(),
        "explicit APPBOOK_REPO_ROOT did not clean the throwaway repo"
    );
}

#[test]
fn dev_clean_refuses_each_test_variable_outside_same_throwaway_root() {
    let target = CleanSandbox::new();
    let other = CleanSandbox::new();

    // Give the target throwaway repo stale items that would be planned/removed if not refused.
    fs::create_dir_all(target.main.join("target")).unwrap();
    fs::write(target.main.join("target/build.bin"), vec![b't'; 8_192]).unwrap();
    run_git(&target.main, &["branch", "br-merged-guard"]);

    // Prepare directories inside the other throwaway root.
    fs::create_dir_all(other.tmp_root()).unwrap();
    fs::create_dir_all(other.gate_tmp()).unwrap();
    fs::create_dir_all(other.shared_targets()).unwrap();
    fs::create_dir_all(other.worktrees_dir()).unwrap();

    let mixed_shared = format!(
        "{}:{}",
        target.shared_targets().display(),
        other.shared_targets().display()
    );

    // Path-valued test variables: target repo and HOME are in `target`, variable points to `other`.
    let path_cases: Vec<(&str, String)> = vec![
        (
            "APPBOOK_CHROME_CACHE_DIR",
            other.chrome_cache.to_str().unwrap().to_string(),
        ),
        (
            "APPBOOK_LOCK_DIR",
            other.lock_dir.to_str().unwrap().to_string(),
        ),
        (
            "APPBOOK_TMP_ROOT",
            other.tmp_root().to_str().unwrap().to_string(),
        ),
        (
            "APPBOOK_GATE_TMP",
            other.gate_tmp().to_str().unwrap().to_string(),
        ),
        (
            "APPBOOK_SHARED_TARGET_DIRS",
            other.shared_targets().to_str().unwrap().to_string(),
        ),
        ("APPBOOK_SHARED_TARGET_DIRS", mixed_shared),
        (
            "APPBOOK_WORKTREES_DIR",
            other.worktrees_dir().to_str().unwrap().to_string(),
        ),
    ];

    for (var_name, val) in &path_cases {
        for args in [&["clean"][..], &["clean", "--yes"][..]] {
            let out = target.run_in_bare_env(&target.main, args, &[(var_name, val.as_str())]);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success(),
                "{var_name}={val} ({args:?}) must be refused:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("REFUSED ") && stdout.contains(var_name),
                "plan must report refusal naming {var_name} ({args:?}):\nstdout:\n{stdout}"
            );
            assert!(
                !stdout.contains("STALE ") && !stdout.contains("REMOVED "),
                "{var_name} ({args:?}) must not plan or remove anything:\nstdout:\n{stdout}"
            );
            assert!(
                target.main.join("target").exists(),
                "{var_name} ({args:?}) removed target/"
            );
            assert!(
                branch_exists(&target.main, "br-merged-guard"),
                "{var_name} ({args:?}) removed branch"
            );
        }
    }

    // Non-path test variables (and incident shape: HOME in `other`, target repo in `target`):
    let non_path_cases: &[(&str, &str)] = &[
        ("APPBOOK_GHOST_MIN_AGE", "0"),
        ("APPBOOK_TMP_MIN_AGE", "0"),
        ("APPBOOK_SHARED_TARGET_MIN_AGE", "0"),
        ("APPBOOK_CACHE_ITEM_MIN_AGE", "0"),
        ("APPBOOK_GATE_TMP_MIN_AGE", "0"),
        ("APPBOOK_CLEAN_NO_PROCFS", "1"),
    ];

    for (var_name, val) in non_path_cases {
        for args in [&["clean"][..], &["clean", "--yes"][..]] {
            let out = other.run_in_bare_env(&target.main, args, &[(var_name, val)]);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success(),
                "{var_name}={val} ({args:?}) with mismatched HOME must be refused:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("REFUSED ") && stdout.contains(var_name),
                "plan must report refusal naming {var_name} ({args:?}):\nstdout:\n{stdout}"
            );
            assert!(
                !stdout.contains("STALE ") && !stdout.contains("REMOVED "),
                "{var_name} ({args:?}) must not plan or remove anything:\nstdout:\n{stdout}"
            );
            assert!(
                target.main.join("target").exists(),
                "{var_name} ({args:?}) removed target/"
            );
            assert!(
                branch_exists(&target.main, "br-merged-guard"),
                "{var_name} ({args:?}) removed branch"
            );
        }
    }

    // A linked worktree placed inside `other` whose git common dir belongs to `target`
    // must also be refused when running with `other`'s test variables.
    let cross_wt = other.root.join("cross-wt");
    run_git(
        &target.main,
        &["worktree", "add", "--detach", cross_wt.to_str().unwrap()],
    );
    fs::create_dir_all(cross_wt.join("target")).unwrap();
    fs::write(cross_wt.join("target/build.bin"), b"cross").unwrap();
    for args in [&["clean"][..], &["clean", "--yes"][..]] {
        let out = other.run_in(&cross_wt, args, &[], &[]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !out.status.success(),
            "cross-root worktree ({args:?}) must be refused:\n{stdout}"
        );
        assert!(
            stdout.contains("REFUSED "),
            "cross-root worktree plan must report REFUSED:\n{stdout}"
        );
        assert!(
            cross_wt.join("target").exists(),
            "cross-root worktree target/ was removed"
        );
    }
    run_git(
        &target.main,
        &["worktree", "remove", "--force", cross_wt.to_str().unwrap()],
    );
}

#[test]
fn dev_clean_script_never_uses_sigkill() {
    let script =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/dev.sh"))
            .unwrap();
    for forbidden in ["kill -KILL", "kill -9", "kill -s KILL", "kill -SIGKILL"] {
        assert!(
            !script.contains(forbidden),
            "scripts/dev.sh must never use {forbidden}"
        );
    }
}

#[test]
fn dev_clean_end_to_end_dry_run_and_apply() {
    let sb = CleanSandbox::new();

    // Main checkout gets a rebuildable target/.
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/main.bin"), vec![b'm'; 16_384]).unwrap();

    // 1. Merged + idle worktree (tip on origin/main) with its own target/.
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
    fs::create_dir_all(wt_merged.join("target")).unwrap();
    fs::write(wt_merged.join("target/m.bin"), vec![b'w'; 8_192]).unwrap();

    // 2. Cherry-picked worktree (patch is in origin/main under a different commit SHA).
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
    run_git(&sb.main, &["cherry-pick", &cherry_sha]);
    run_git(&sb.main, &["push", "origin", "main"]);

    // 3. Squash-merged worktree (tip matches gh merged PR #42, not ancestor, not cherry-clean).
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

    // 4. Standalone squash-merged branch (no worktree) + reused branch whose tip moved past PR.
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

    // 5. Dirty worktree (2 uncommitted files: 1 modified tracked + 1 untracked).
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

    // 6. Unmerged worktree with target/ -> worktree kept, ONLY target/ removed.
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
    fs::create_dir_all(wt_unmerged.join("target")).unwrap();
    fs::write(wt_unmerged.join("target/u.bin"), vec![b'u'; 12_288]).unwrap();

    // 7. Live agent worktree (dv-30) with target/ -> both worktree and target/ kept.
    let wt_agent = sb.root.join("dv-30");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "dv-30", wt_agent.to_str().unwrap()],
    );
    fs::create_dir_all(wt_agent.join("target")).unwrap();
    fs::write(wt_agent.join("target/a.bin"), vec![b'a'; 8_192]).unwrap();

    // 8. Worktree with an active process whose cwd is inside it -> kept.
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

    // 9. Chrome cache: one old version + one pinned version.
    let old_chrome = sb.chrome_cache.join("131.0.6778.87");
    let pinned_chrome = sb.chrome_cache.join("156.0.8078.4");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::create_dir_all(&pinned_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), vec![b'c'; 24_576]).unwrap();
    fs::write(pinned_chrome.join("chrome"), vec![b'p'; 24_576]).unwrap();

    // 10. Locks: one with dead PID, one with live PID (this test process).
    let dead_lock = sb.lock_dir.join("stale.lock");
    let live_lock = sb.lock_dir.join("active.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::create_dir_all(&live_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    fs::write(live_lock.join("pid"), format!("{}\n", std::process::id())).unwrap();

    // Stub `gh` and `agent-fleet` on PATH.
    sb.write_stub(
        "gh",
        &format!(
            "#!/bin/sh\nprintf 'wt-squash\\t{wt_squash_tip}\\t42\\n'\nprintf 'br-squash\\t{br_squash_tip}\\t43\\n'\nprintf 'br-reused\\t{br_reused_old_tip}\\t44\\n'\n"
        ),
    );
    sb.write_stub(
        "agent-fleet",
        "#!/bin/sh\nprintf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\nprintf 'agent:host/appbook/dv-30 working 5m devin impl appbook-lead - task:appbook/30\\n'\n",
    );

    // ── Dry run ─────────────────────────────────────────────────────────────────────────────
    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    let dry_err = String::from_utf8_lossy(&dry.stderr);
    assert!(
        dry.status.success(),
        "dry run failed:\nstdout:\n{dry_out}\nstderr:\n{dry_err}"
    );

    // Verify expected KEEP reasons.
    assert!(
        dry_out.contains(&format!("KEEP {} main checkout", sb.main.display())),
        "missing main KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("KEEP {} 2 uncommitted files", wt_dirty.display())),
        "missing dirty KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "KEEP {} unmerged (wt-unmerged)",
            wt_unmerged.display()
        )),
        "missing unmerged KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("KEEP {} live agent dv-30", wt_agent.display())),
        "missing live agent worktree KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "KEEP {}/target live agent dv-30",
            wt_agent.display()
        )),
        "missing live agent target KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("KEEP {} active process pid ", wt_busy.display())),
        "missing active process KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains("KEEP branch br-reused unmerged"),
        "missing reused branch KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "KEEP {} pinned Chrome version (156.0.8078.4)",
            pinned_chrome.display()
        )),
        "missing pinned Chrome KEEP:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "KEEP {} held by pid {}",
            live_lock.display(),
            std::process::id()
        )),
        "missing live lock KEEP:\n{dry_out}"
    );
    assert!(dry_out.contains("Total:"), "missing Total line:\n{dry_out}");
    assert!(
        dry_out.contains("dry run"),
        "missing dry run footer:\n{dry_out}"
    );

    // Verify expected STALE items (and no duplicate target for wt-merged).
    let dry_stale = stale_items(&dry_out);
    let has = |kind: &str, target: &str| dry_stale.iter().any(|(k, t)| k == kind && t == target);
    assert!(
        has("worktree", wt_merged.to_str().unwrap()),
        "{dry_stale:?}"
    );
    assert!(
        has("worktree", wt_cherry.to_str().unwrap()),
        "{dry_stale:?}"
    );
    assert!(
        has("worktree", wt_squash.to_str().unwrap()),
        "{dry_stale:?}"
    );
    assert!(has("branch", "wt-merged"), "{dry_stale:?}");
    assert!(has("branch", "wt-cherry"), "{dry_stale:?}");
    assert!(has("branch", "wt-squash"), "{dry_stale:?}");
    assert!(has("branch", "br-squash"), "{dry_stale:?}");
    assert!(has("branch", "br-copy-squash"), "{dry_stale:?}");
    assert!(
        has("target", sb.main.join("target").to_str().unwrap()),
        "{dry_stale:?}"
    );
    assert!(
        has("target", wt_unmerged.join("target").to_str().unwrap()),
        "{dry_stale:?}"
    );
    assert!(
        !has("target", wt_merged.join("target").to_str().unwrap()),
        "stale worktree target should not be double-listed: {dry_stale:?}"
    );
    assert!(
        !has("target", wt_agent.join("target").to_str().unwrap()),
        "live agent target should not be stale: {dry_stale:?}"
    );
    assert!(has("chrome", old_chrome.to_str().unwrap()), "{dry_stale:?}");
    assert!(has("lock", dead_lock.to_str().unwrap()), "{dry_stale:?}");
    assert!(
        !has("worktree", sb.main.to_str().unwrap()),
        "main checkout must never be stale"
    );

    // Dry run must change NOTHING on disk.
    assert!(wt_merged.exists());
    assert!(wt_cherry.exists());
    assert!(wt_squash.exists());
    assert!(branch_exists(&sb.main, "br-squash"));
    assert!(sb.main.join("target").exists());
    assert!(wt_unmerged.join("target").exists());
    assert!(old_chrome.exists());
    assert!(dead_lock.exists());

    // ── Apply (--yes) ───────────────────────────────────────────────────────────────────────
    let apply = sb.run(&["clean", "--yes"]);
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    let apply_err = String::from_utf8_lossy(&apply.stderr);
    assert!(
        apply.status.success(),
        "--yes failed:\nstdout:\n{apply_out}\nstderr:\n{apply_err}"
    );

    // --yes must apply the EXACT list the dry run reported.
    assert_eq!(
        stale_items(&apply_out),
        dry_stale,
        "apply plan diverged from dry run"
    );
    assert_eq!(
        removed_items(&apply_out),
        dry_stale,
        "removed items diverged from dry run"
    );
    assert!(
        apply_out.contains("Freed:"),
        "missing Freed summary:\n{apply_out}"
    );

    // Verify removals.
    assert!(!wt_merged.exists());
    assert!(!wt_cherry.exists());
    assert!(!wt_squash.exists());
    assert!(!branch_exists(&sb.main, "wt-merged"));
    assert!(!branch_exists(&sb.main, "wt-cherry"));
    assert!(!branch_exists(&sb.main, "wt-squash"));
    assert!(!branch_exists(&sb.main, "br-squash"));
    assert!(!branch_exists(&sb.main, "br-copy-squash"));
    assert!(!sb.main.join("target").exists());
    assert!(!wt_unmerged.join("target").exists());
    assert!(!old_chrome.exists());
    assert!(!dead_lock.exists());

    // Verify everything kept is still intact.
    assert!(sb.main.exists());
    assert!(wt_dirty.exists());
    assert!(wt_dirty.join("untracked.txt").exists());
    assert!(branch_exists(&sb.main, "wt-dirty"));
    assert!(wt_unmerged.exists());
    assert!(branch_exists(&sb.main, "wt-unmerged"));
    assert!(wt_agent.exists());
    assert!(wt_agent.join("target").exists());
    assert!(branch_exists(&sb.main, "dv-30"));
    assert!(wt_busy.exists());
    assert!(branch_exists(&sb.main, "wt-busy"));
    assert!(branch_exists(&sb.main, "br-reused"));
    assert!(pinned_chrome.exists());
    assert!(live_lock.exists());

    // Second dry run should report nothing stale.
    let second = sb.run(&["clean"]);
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(second.status.success());
    assert!(
        second_out.contains("Nothing stale (0 B)."),
        "expected nothing stale after --yes:\n{second_out}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn dev_clean_terminal_default_no_and_rechecks_changed_items() {
    if !command_exists("expect") || !command_exists("bash") {
        return;
    }
    let sb = CleanSandbox::new();

    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), b"build").unwrap();
    let wt = sb.root.join("wt-recheck");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "wt-recheck", wt.to_str().unwrap()],
    );
    let dead_lock = sb.lock_dir.join("recheck.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    let tmp_root = sb.tmp_root();
    let old_profile = tmp_root.join("appbook-chrome-2000001");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("old-state"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    let no = sb.run_pty("no", ":");
    let no_out = String::from_utf8_lossy(&no.stdout);
    assert!(
        no.status.success(),
        "terminal dry run failed:\n{no_out}\n{}",
        String::from_utf8_lossy(&no.stderr)
    );
    assert!(
        no_out.contains("Not applied"),
        "empty terminal answer must default to no:\n{no_out}"
    );
    assert!(sb.main.join("target").exists());
    assert!(wt.exists());
    assert!(dead_lock.exists());

    let mutation = format!(
        "printf changed > {}; printf '1\\n' > {}; printf new > {}; ( cd {} && bash -c 'exec -a cargo sleep 3' >/dev/null 2>&1 ) & sleep 0.2",
        shell_quote(wt.join("changed.txt").to_str().unwrap()),
        shell_quote(dead_lock.join("pid").to_str().unwrap()),
        shell_quote(old_profile.join("new-state").to_str().unwrap()),
        shell_quote(sb.main.to_str().unwrap())
    );
    let yes = sb.run_pty("yes", &mutation);
    let yes_out = String::from_utf8_lossy(&yes.stdout);
    assert!(
        yes.status.success(),
        "terminal apply failed:\n{yes_out}\n{}",
        String::from_utf8_lossy(&yes.stderr)
    );
    assert!(
        yes_out.contains(&format!(
            "KEEP target {}/target recheck:",
            sb.main.display()
        )),
        "target was not revalidated:\n{yes_out}"
    );
    assert!(
        yes_out.contains(&format!(
            "KEEP worktree {} recheck: uncommitted work since plan",
            wt.display()
        )),
        "dirty worktree was not revalidated:\n{yes_out}"
    );
    assert!(
        yes_out.contains(&format!(
            "KEEP lock {} recheck: holder pid changed",
            dead_lock.display()
        )),
        "lock was not revalidated:\n{yes_out}"
    );
    assert!(
        yes_out.contains(&format!(
            "KEEP temp-group {} recheck: modified since plan",
            old_profile.display()
        )),
        "appbook temp group was not revalidated:\n{yes_out}"
    );
    assert!(
        sb.main.join("target").exists(),
        "target removed while cargo ran"
    );
    assert!(wt.join("changed.txt").exists(), "dirty worktree removed");
    assert!(dead_lock.exists(), "lock with a live holder removed");
    assert!(old_profile.exists(), "modified appbook temp dir removed");
}

#[test]
fn dev_clean_skips_target_when_cargo_is_running_in_worktree() {
    let sb = CleanSandbox::new();
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), vec![b'b'; 8_192]).unwrap();

    // Spawn `sh` with argv[0] = "cargo" so `ps` reports a running `cargo` with cwd inside `main`.
    let _cargo_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args(["-c", "sleep 60; :"])
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn fake cargo"),
    );

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "clean failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target running cargo/rustc",
            sb.main.display()
        )),
        "expected running cargo/rustc KEEP:\n{stdout}"
    );
    assert!(
        sb.main.join("target").exists(),
        "target/ must not be deleted while cargo is running"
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

    // Browser-owned or non-appbook temp entries must NEVER be touched.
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

    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry.status.success(),
        "dry failed:\n{dry_out}\n{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        dry_out.contains(&format!("STALE temp-group {} ", tmp_root.display())),
        "missing temp-group plan:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("KEEP {} held by process", held_profile.display())),
        "missing held KEEP reason:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("KEEP {} symlink temp entry", linked.display())),
        "missing symlink KEEP reason:\n{dry_out}"
    );
    assert!(
        !dry_out.contains(&format!("STALE temp-group {}", fresh_profile.display())),
        "fresh profile must not be stale:\n{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "KEEP {} 1 young appbook temp entry younger than 86400s",
            tmp_root.display()
        )),
        "missing young appbook temp KEEP group:\n{dry_out}"
    );
    assert!(old_profile.exists());
    assert!(old_clean_work.exists());
    assert!(old_chrome_file.exists());

    let apply = sb.run(&["clean", "--yes"]);
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "apply failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert!(
        !old_profile.exists(),
        "old appbook-chrome profile was not removed"
    );
    assert!(
        !old_clean_work.exists(),
        "old appbook-dev-clean temp dir was not removed"
    );
    assert!(
        old_chrome_file.exists(),
        "a Chrome temp file must never be swept"
    );
    assert!(
        old_chromium_file.exists(),
        "a Chromium temp file must never be swept"
    );
    assert!(
        old_browser_dir.exists(),
        "a browser automation temp dir must never be swept"
    );
    assert!(
        non_numeric_profile.exists(),
        "non-numeric appbook-chrome dir must never be swept"
    );
    assert!(held_profile.exists(), "held profile must survive");
    assert!(linked.exists(), "symlinked entry must survive");
    assert!(fresh_profile.exists(), "fresh profile must survive");
}

#[test]
fn dev_clean_sweeps_idle_shared_targets_and_keeps_held_targets() {
    let sb = CleanSandbox::new();
    let shared = sb.shared_targets();

    let idle = shared.join("wt-idle");
    fs::create_dir_all(idle.join("debug")).unwrap();
    fs::write(idle.join("debug/build.bin"), vec![b'i'; 4096]).unwrap();
    age_tree(&idle, 8 * 86400);

    let held = shared.join("wt-held");
    fs::create_dir_all(held.join("debug")).unwrap();
    fs::write(held.join("debug/open.o"), b"held").unwrap();
    age_tree(&held, 8 * 86400);
    let _held_build = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args(["-c", "sleep 60; :"])
            .env("CARGO_TARGET_DIR", &held)
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn fake shared-target build"),
    );

    let held_args = shared.join("wt-held-args");
    fs::create_dir_all(held_args.join("debug")).unwrap();
    fs::write(held_args.join("debug/arg.o"), b"held").unwrap();
    age_tree(&held_args, 8 * 86400);
    let _held_args_build = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args([
                "-c",
                "sleep 60",
                "cargo",
                "--target-dir",
                held_args.to_str().unwrap(),
            ])
            .current_dir(&sb.main)
            .spawn()
            .expect("failed to spawn fake argument shared-target build"),
    );

    let fresh = shared.join("wt-fresh");
    fs::create_dir_all(fresh.join("debug")).unwrap();

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("STALE shared-target {} ", idle.display())),
        "missing idle shared target plan:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} shared cargo target held by process",
            held.display()
        )),
        "missing held shared target KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} shared cargo target held by process",
            held_args.display()
        )),
        "missing argument-held shared target KEEP:\n{stdout}"
    );
    assert!(!idle.exists(), "idle shared target was not removed");
    assert!(held.exists(), "held shared target must survive");
    assert!(
        held_args.exists(),
        "argument-held shared target must survive"
    );
    assert!(fresh.exists(), "fresh shared target must survive");
}

#[test]
fn dev_clean_discovers_project_named_shared_target_caches() {
    let sb = CleanSandbox::new();
    let discovered = sb.cache_dir().join("appbook-cargo-target");
    fs::create_dir_all(discovered.join("debug")).unwrap();
    fs::write(discovered.join("debug/build.bin"), b"build").unwrap();
    age_tree(&discovered, 8 * 86400);
    let other = sb.cache_dir().join("other-cargo-target");
    fs::create_dir_all(other.join("debug")).unwrap();
    age_tree(&other, 8 * 86400);

    let out = sb.run_with_env(&["clean", "--yes"], &[], &["APPBOOK_SHARED_TARGET_DIRS"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("STALE shared-target {} ", discovered.display())),
        "missing discovered shared target plan:\n{stdout}"
    );
    assert!(
        !discovered.exists(),
        "discovered project shared target was not removed"
    );
    assert!(other.exists(), "another project's target cache was removed");
}

#[test]
fn dev_clean_sweeps_gate_tmp_by_liveness_and_keeps_unreadable_git() {
    let sb = CleanSandbox::new();
    let gate = sb.gate_tmp();
    fs::create_dir_all(&gate).unwrap();

    let original = gate.join("gate.original");
    run_git(
        &sb.main,
        &["worktree", "add", "--detach", original.to_str().unwrap()],
    );
    let stale = gate.join("gate.moved00");
    fs::rename(&original, &stale).unwrap();
    age_tree(&stale, 2 * 86400);

    let held = gate.join("gate.held00");
    fs::create_dir_all(&held).unwrap();
    fs::write(held.join("artifact"), b"held").unwrap();
    age_tree(&held, 2 * 86400);
    let _held_open = fs::File::open(held.join("artifact")).unwrap();

    let dangling = gate.join("gate.dangle");
    fs::create_dir_all(&dangling).unwrap();
    let common = run_git(
        &sb.main,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    fs::write(
        dangling.join(".git"),
        format!("gitdir: {common}/worktrees/missing\n"),
    )
    .unwrap();
    fs::write(dangling.join("artifact"), b"unknown").unwrap();
    age_tree(&dangling, 2 * 86400);

    let out = sb.run_with_env(
        &["clean", "--yes"],
        &[("APPBOOK_GATE_TMP_MIN_AGE", "0")],
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("STALE gate-tmp-group {} ", gate.display())),
        "missing gate-tmp plan:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} gate-tmp entry held by process",
            held.display()
        )),
        "missing held gate KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} git metadata unreadable",
            dangling.display()
        )),
        "missing unreadable git KEEP:\n{stdout}"
    );
    assert!(
        !stale.exists(),
        "stale gate temp entry was not removed:\n{stdout}"
    );
    assert!(held.exists(), "held gate temp entry must survive");
    assert!(dangling.exists(), "unverifiable git checkout must survive");
}

#[test]
fn dev_clean_keeps_unowned_entries_in_the_legacy_gate_tmp_root() {
    let sb = CleanSandbox::new();
    let gate = sb.cache_dir().join("gate-tmp");
    let unknown = gate.join("gate.unknown");
    fs::create_dir_all(&unknown).unwrap();
    fs::write(unknown.join("artifact"), b"not ours to judge").unwrap();
    age_tree(&unknown, 2 * 86400);

    let out = sb.run_with_env(&["clean", "--yes"], &[], &["APPBOOK_GATE_TMP"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("KEEP {} not provably ours", unknown.display())),
        "missing ownership KEEP:\n{stdout}"
    );
    assert!(unknown.exists(), "an unowned gate-tmp entry was removed");
}

#[test]
fn dev_clean_sweeps_only_safe_appbook_cache_checkouts() {
    let sb = CleanSandbox::new();
    let cache = sb.cache_dir();
    fs::create_dir_all(&cache).unwrap();

    let clone_cache = |name: &str| -> PathBuf {
        let dest = cache.join(name);
        run_git(
            &sb.root,
            &["clone", sb.origin.to_str().unwrap(), dest.to_str().unwrap()],
        );
        run_git(&dest, &["config", "user.email", "test@example.com"]);
        run_git(&dest, &["config", "user.name", "Test User"]);
        dest
    };

    let clean = clone_cache("appbook-accept");
    let dirty = clone_cache("appbook-dirty");
    fs::write(dirty.join("dirty.txt"), "dirty\n").unwrap();
    let unpushed = clone_cache("appbook-unpushed");
    fs::write(unpushed.join("unpushed.txt"), "unpushed\n").unwrap();
    run_git(&unpushed, &["add", "unpushed.txt"]);
    run_git(&unpushed, &["commit", "-m", "unpushed"]);
    let stashed = clone_cache("appbook-stashed");
    fs::write(stashed.join("src/thumbs.rs"), "changed\n").unwrap();
    run_git(&stashed, &["stash", "push", "-m", "saved"]);
    let held = clone_cache("appbook-held");
    fs::write(held.join("held-open.txt"), "held\n").unwrap();
    let _held_open = fs::File::open(held.join("held-open.txt")).unwrap();
    let fresh = clone_cache("appbook-fresh");

    let plain_dir = cache.join("appbook-ref");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::write(plain_dir.join("note"), b"hand made").unwrap();
    let plain_file = cache.join("appbook-notes.out");
    fs::write(&plain_file, b"hand made log").unwrap();
    let fresh_plain = cache.join("appbook-fresh-plain");
    fs::create_dir_all(&fresh_plain).unwrap();
    fs::write(fresh_plain.join("note"), b"still not ours").unwrap();

    for path in [&clean, &dirty, &unpushed, &stashed, &held, &plain_dir] {
        age_tree(path, 3 * 3600);
    }
    age_tree(&plain_file, 3 * 3600);

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("STALE cache-item {} ", clean.display())),
        "missing clean cache checkout plan:\n{stdout}"
    );
    for (path, reason) in [
        (&dirty, "uncommitted work"),
        (&unpushed, "unpushed work"),
        (&stashed, "stashed work"),
        (&plain_dir, "not provably ours"),
    ] {
        assert!(
            stdout.contains(&format!("KEEP {} {}", path.display(), reason)),
            "missing {reason} KEEP for {}:\n{stdout}",
            path.display()
        );
    }
    assert!(
        stdout.contains(&format!("KEEP {} not provably ours", plain_file.display())),
        "missing plain-file KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("KEEP {} not provably ours", fresh_plain.display())),
        "missing fresh plain-entry KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} cache entry held by process",
            held.display()
        )),
        "missing held cache KEEP:\n{stdout}"
    );
    assert!(
        !stdout.contains(&format!("STALE cache-item {} ", fresh.display())),
        "fresh cache checkout must not be planned:\n{stdout}"
    );
    assert!(!clean.exists(), "safe cache checkout was not removed");
    for path in [
        &dirty,
        &unpushed,
        &stashed,
        &held,
        &fresh,
        &plain_dir,
        &fresh_plain,
    ] {
        assert!(path.exists(), "{} was removed", path.display());
    }
    assert!(plain_file.exists(), "plain cache file was removed");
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

    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry.status.success(),
        "dry failed:\n{dry_out}\n{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        dry_out.contains("STALE remote-ref origin/gone-upstream — no longer exists on origin"),
        "missing remote ref plan:\n{dry_out}"
    );

    let apply = sb.run(&["clean", "--yes"]);
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "apply failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let still_there = Command::new("git")
        .current_dir(&sb.main)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            "refs/remotes/origin/gone-upstream",
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(!still_there, "stale remote-tracking ref survived");
}

#[test]
fn dev_clean_stops_old_ghost_processes_and_keeps_live_agents() {
    let sb = CleanSandbox::new();
    sb.write_stub(
        "agent-fleet",
        "#!/bin/sh\nprintf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\nprintf 'agent:host/appbook/dv-live working 5m devin impl appbook-lead - task:appbook/1\\n'\n",
    );

    let worktrees = sb.worktrees_dir();
    fs::create_dir_all(&worktrees).unwrap();
    let gone_tree = worktrees.join("dv-gone");
    let live_tree = worktrees.join("dv-live");
    fs::create_dir_all(&gone_tree).unwrap();
    fs::create_dir_all(&live_tree).unwrap();
    let mut gone_child = spawn_detached(Command::new("sleep").arg("60").current_dir(&gone_tree));
    let live_child = spawn_detached(Command::new("sleep").arg("60").current_dir(&live_tree));
    let mut argv_child = spawn_detached(Command::new("/bin/sh").args([
        "-c",
        "sleep 60",
        "sh",
        worktrees.join("dv-argv").to_str().unwrap(),
    ]));
    let term_tree = worktrees.join("dv-term");
    fs::create_dir_all(&term_tree).unwrap();
    let ready_flag = sb.root.join("term-trap-ready");
    let term_child = spawn_detached(
        Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' TERM; printf ready > \"$1\"; while :; do sleep 1; done",
                "sh",
                ready_flag.to_str().unwrap(),
            ])
            .current_dir(&term_tree)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    );
    let _term_guard = KillOnDrop(term_child);
    let _live_guard = KillOnDrop(live_child);
    for _ in 0..100 {
        if ready_flag.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(ready_flag.exists(), "term-ignoring child did not arm trap");
    fs::remove_dir_all(&gone_tree).unwrap();
    fs::remove_dir_all(&live_tree).unwrap();
    fs::remove_dir_all(&term_tree).unwrap();

    let recent = sb.run(&["clean"]);
    let recent_out = String::from_utf8_lossy(&recent.stdout);
    assert!(recent.status.success());
    assert!(
        recent_out.contains("too recent to retire safely"),
        "missing young-process KEEP:\n{recent_out}"
    );
    assert!(pid_alive(gone_child.id()));

    let apply = sb.run_with_env(&["clean", "--yes"], &[("APPBOOK_GHOST_MIN_AGE", "0")], &[]);
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "apply failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert!(
        apply_out.contains(&format!("STALE process {} ", gone_child.id())),
        "missing cwd ghost plan:\n{apply_out}"
    );
    assert!(
        apply_out.contains(&format!("STALE process {} ", argv_child.id())),
        "missing argv ghost plan:\n{apply_out}"
    );
    assert!(
        apply_out.contains("live agent dv-live"),
        "missing live-agent process KEEP:\n{apply_out}"
    );
    assert!(
        apply_out.contains(&format!(
            "KEEP process {} recheck: did not exit after TERM (sh)",
            _term_guard.0.id()
        )),
        "TERM-only cleanup escalated or hid the survivor:\n{apply_out}"
    );
    assert!(
        pid_alive(_term_guard.0.id()),
        "a process ignoring TERM was killed anyway"
    );

    for child in [&mut gone_child, &mut argv_child] {
        for _ in 0..30 {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            child.try_wait().unwrap().is_some(),
            "ghost process {} was not stopped",
            child.id()
        );
    }
    assert!(
        pid_alive(_live_guard.0.id()),
        "live agent process was stopped"
    );
}

#[test]
fn dev_clean_failed_lsof_keeps_open_file_dependents() {
    let sb = CleanSandbox::new();
    let tmp_root = sb.tmp_root();
    let old_profile = tmp_root.join("appbook-chrome-1000009");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);
    sb.write_stub("lsof", "#!/bin/sh\nexit 1\n");

    let out = sb.run_with_env(
        &["clean", "--yes"],
        &[("APPBOOK_CLEAN_NO_PROCFS", "1")],
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} open files unreadable",
            old_profile.display()
        )),
        "missing lsof failure KEEP:\n{stdout}"
    );
    assert!(
        old_profile.exists(),
        "appbook temp entry removed while open files were unknown"
    );
}

#[test]
fn dev_clean_failed_inventory_tools_keep_dependents() {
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

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("KEEP merged-pull-request lookup unknown"),
        "missing gh failure KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("KEEP {} live agents unknown", wt.display())),
        "missing agent-fleet failure KEEP:\n{stdout}"
    );
    assert!(
        wt.exists(),
        "worktree removed while agent state was unknown"
    );
}

#[test]
fn dev_clean_failed_ps_and_fetch_keep_merge_dependents() {
    let sb = CleanSandbox::new();
    let wt = sb.root.join("wt-fetch-unknown");
    run_git(
        &sb.main,
        &[
            "worktree",
            "add",
            "-b",
            "wt-fetch-unknown",
            wt.to_str().unwrap(),
        ],
    );
    let ps_dead_lock = sb.lock_dir.join("ps-dead.lock");
    fs::create_dir_all(&ps_dead_lock).unwrap();
    fs::write(ps_dead_lock.join("pid"), "99999999\n").unwrap();
    sb.write_stub("ps", "#!/bin/sh\nexit 1\n");

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("KEEP {} process table unreadable", wt.display())),
        "missing ps failure KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} process table unreadable",
            ps_dead_lock.display()
        )),
        "missing dead-lock ps failure KEEP:\n{stdout}"
    );
    assert!(
        ps_dead_lock.exists(),
        "dead-looking lock removed while ps failed"
    );
    assert!(wt.exists(), "worktree removed while processes were unknown");

    fs::remove_file(sb.stub_bin.join("ps")).unwrap();
    run_git(
        &sb.main,
        &[
            "remote",
            "set-url",
            "origin",
            sb.root.join("missing-origin.git").to_str().unwrap(),
        ],
    );
    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("KEEP {} merge status unknown", wt.display())),
        "missing fetch failure KEEP:\n{stdout}"
    );
    assert!(
        stdout.contains("KEEP remote-tracking refs fetch failed"),
        "remote refs were pruned while fetch failed:\n{stdout}"
    );
    assert!(
        wt.exists(),
        "worktree removed while merge state was unknown"
    );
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

    let out = sb.run(&["clean", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "detached clean failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(&format!(
            "STALE worktree {} — tip is on origin/main",
            wt_det_merged.display()
        )),
        "expected merged detached STALE:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {} unmerged (detached HEAD)",
            wt_det_unmerged.display()
        )),
        "expected unmerged detached KEEP:\n{stdout}"
    );
    assert!(!wt_det_merged.exists());
    assert!(wt_det_unmerged.exists());
}
