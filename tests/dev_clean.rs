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
    retire_log: PathBuf,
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
            .env_remove("XDG_CACHE_HOME");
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

    let out_no_args = sb.run_in(&non_git, &[], &[], &[]);
    assert!(out_no_args.status.success());
    let text = String::from_utf8_lossy(&out_no_args.stdout);
    assert!(text.contains("./dev clean [--yes]"), "got: {text}");
    assert!(text.contains("./dev help"), "got: {text}");

    let out_help = sb.run_in(&non_git, &["help"], &[], &[]);
    assert!(out_help.status.success());
    assert_eq!(out_no_args.stdout, out_help.stdout);

    let out_bad = sb.run_in(&non_git, &["does-not-exist"], &[], &[]);
    assert_eq!(out_bad.status.code(), Some(2));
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

    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), b"build").unwrap();

    for args in [&["clean"][..], &["clean", "--yes"][..]] {
        let out = sb.run_in(&non_git, args, &[], &["APPBOOK_CLEAN_TEST_ROOT"]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "must fail outside git repo:\n{stdout}"
        );
        assert!(stderr.contains("not inside a git repository"), "{stderr}");
        assert!(!stdout.contains("STALE ") && !stdout.contains("REMOVED "));
    }

    let bad_explicit = sb.run_in(
        &non_git,
        &["clean", "--yes"],
        &[("APPBOOK_REPO_ROOT", non_git.to_str().unwrap())],
        &[],
    );
    assert!(!bad_explicit.status.success());

    let explicit = sb.run_in(
        &non_git,
        &["clean", "--yes"],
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

    fs::create_dir_all(target.main.join("target")).unwrap();
    fs::write(target.main.join("target/build.bin"), vec![b't'; 8_192]).unwrap();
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

    for args in [&["clean"][..], &["clean", "--yes"][..]] {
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
    }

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
        assert!(!out.status.success());
        assert!(stdout.contains("REFUSED ") && stdout.contains("git dir"));
        assert!(cross_wt.join("target").exists());
    }
    run_git(
        &target.main,
        &["worktree", "remove", "--force", cross_wt.to_str().unwrap()],
    );
}

#[test]
fn dev_clean_end_to_end_dry_run_and_apply() {
    let sb = CleanSandbox::new();

    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/main.bin"), vec![b'm'; 16_384]).unwrap();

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
    fs::create_dir_all(wt_merged.join("target")).unwrap();
    fs::write(wt_merged.join("target/m.bin"), vec![b'w'; 8_192]).unwrap();

    // 2. Cherry-picked worktree -> retired via agent-fleet, branch via -D.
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
    fs::create_dir_all(wt_unmerged.join("target")).unwrap();
    fs::write(wt_unmerged.join("target/u.bin"), vec![b'u'; 12_288]).unwrap();

    let wt_agent = sb.root.join("dv-30");
    run_git(
        &sb.main,
        &["worktree", "add", "-b", "dv-30", wt_agent.to_str().unwrap()],
    );
    fs::create_dir_all(wt_agent.join("target")).unwrap();
    fs::write(wt_agent.join("target/a.bin"), vec![b'a'; 8_192]).unwrap();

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

    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry.status.success(),
        "dry run failed:\n{dry_out}\n{}",
        String::from_utf8_lossy(&dry.stderr)
    );

    assert!(dry_out.contains(&format!("KEEP {} main checkout", sb.main.display())));
    assert!(dry_out.contains(&format!("KEEP {} 2 uncommitted files", wt_dirty.display())));
    assert!(dry_out.contains(&format!(
        "KEEP {} unmerged (wt-unmerged)",
        wt_unmerged.display()
    )));
    assert!(dry_out.contains(&format!("KEEP {} live agent dv-30", wt_agent.display())));
    assert!(dry_out.contains(&format!(
        "KEEP {}/target live agent dv-30",
        wt_agent.display()
    )));
    assert!(dry_out.contains(&format!("KEEP {} active process pid ", wt_busy.display())));
    assert!(dry_out.contains("KEEP branch br-reused unmerged"));
    assert!(dry_out.contains(&format!(
        "KEEP {} pinned Chrome version (156.0.8078.4)",
        pinned_chrome.display()
    )));
    assert!(dry_out.contains(&format!(
        "KEEP {} held by pid {}",
        live_lock.display(),
        std::process::id()
    )));

    let dry_stale = stale_items(&dry_out);
    let has = |kind: &str, target: &str| dry_stale.iter().any(|(k, t)| k == kind && t == target);
    assert!(has("worktree", wt_merged.to_str().unwrap()));
    assert!(has("worktree", wt_cherry.to_str().unwrap()));
    assert!(has("worktree", wt_squash.to_str().unwrap()));
    assert!(has("branch", "wt-merged"));
    assert!(has("branch", "wt-cherry"));
    assert!(has("branch", "wt-squash"));
    assert!(has("branch", "br-squash"));
    assert!(has("branch", "br-copy-squash"));
    assert!(has("target", sb.main.join("target").to_str().unwrap()));
    assert!(has("target", wt_unmerged.join("target").to_str().unwrap()));
    assert!(!has("target", wt_merged.join("target").to_str().unwrap()));
    assert!(!has("target", wt_agent.join("target").to_str().unwrap()));
    assert!(has("chrome", old_chrome.to_str().unwrap()));
    assert!(has("lock", dead_lock.to_str().unwrap()));
    assert!(!sb.retire_log.exists(), "dry run must not invoke retire");

    let apply = sb.run(&["clean", "--yes"]);
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "--yes failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert_eq!(stale_items(&apply_out), dry_stale);
    assert_eq!(removed_items(&apply_out), dry_stale);

    let retired = fs::read_to_string(&sb.retire_log).unwrap();
    assert!(retired.contains(wt_merged.to_str().unwrap()));
    assert!(retired.contains(wt_cherry.to_str().unwrap()));
    assert!(retired.contains(wt_squash.to_str().unwrap()));

    assert!(!wt_merged.exists() && !wt_cherry.exists() && !wt_squash.exists());
    assert!(!branch_exists(&sb.main, "wt-merged"));
    assert!(!branch_exists(&sb.main, "wt-cherry"));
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

    let out = sb.run_in(&sb.main, &["clean", "--yes"], &[("PATH", &path_env)], &[]);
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
    let dead_lock = sb.lock_dir().join("recheck.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    let old_profile = sb.tmp_root().join("appbook-chrome-2000001");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("old-state"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    let no = sb.run_pty("no", ":");
    let no_out = String::from_utf8_lossy(&no.stdout);
    assert!(no.status.success(), "terminal dry run failed:\n{no_out}");
    assert!(no_out.contains("Not applied"));
    assert!(sb.main.join("target").exists() && wt.exists() && dead_lock.exists());

    let mutation = format!(
        "printf changed > {}; printf '1\\n' > {}; printf new > {}; ( cd {} && bash -c 'exec -a cargo sleep 3' >/dev/null 2>&1 ) & sleep 0.2",
        shell_quote(wt.join("changed.txt").to_str().unwrap()),
        shell_quote(dead_lock.join("pid").to_str().unwrap()),
        shell_quote(old_profile.join("new-state").to_str().unwrap()),
        shell_quote(sb.main.to_str().unwrap())
    );
    let yes = sb.run_pty("yes", &mutation);
    let yes_out = String::from_utf8_lossy(&yes.stdout);
    assert!(yes.status.success(), "terminal apply failed:\n{yes_out}");
    assert!(yes_out.contains(&format!(
        "KEEP target {}/target recheck:",
        sb.main.display()
    )));
    assert!(yes_out.contains(&format!(
        "KEEP worktree {} recheck: uncommitted work since plan",
        wt.display()
    )));
    assert!(yes_out.contains(&format!(
        "KEEP branch wt-recheck recheck: checked out in {}",
        wt.display()
    )));
    assert!(yes_out.contains(&format!(
        "KEEP lock {} recheck: holder pid changed",
        dead_lock.display()
    )));
    assert!(yes_out.contains(&format!(
        "KEEP temp-group {} recheck: modified since plan",
        old_profile.display()
    )));
    assert!(sb.main.join("target").exists() && wt.join("changed.txt").exists());
    assert!(dead_lock.exists() && old_profile.exists());
}

#[test]
fn dev_clean_skips_target_when_cargo_is_running_in_worktree() {
    let sb = CleanSandbox::new();
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), vec![b'b'; 8_192]).unwrap();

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

    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry.status.success(), "dry failed:\n{dry_out}");
    assert!(dry_out.contains(&format!("STALE temp-group {} ", tmp_root.display())));
    assert!(dry_out.contains(&format!("KEEP {} held by process", held_profile.display())));
    assert!(dry_out.contains(&format!("KEEP {} symlink temp entry", linked.display())));
    assert!(dry_out.contains(&format!(
        "KEEP {} 1 young appbook temp entry younger than 86400s",
        tmp_root.display()
    )));

    let apply = sb.run(&["clean", "--yes"]);
    assert!(apply.status.success());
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
                "sleep 60",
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

    let out = sb.run(&["clean", "--yes"]);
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
    sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");

    // Finding 6: main target/ must be cleaned on macOS without procfs.
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/main.bin"), vec![b'm'; 8_192]).unwrap();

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

    let out = sb.run(&["clean", "--yes"]);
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
        "sleep 60",
        "sh",
        &format!("{};", live_tree.display()),
    ])));

    fs::remove_dir_all(&gone_tree).unwrap();
    fs::remove_dir_all(&live_tree).unwrap();

    let out = sb.run(&["clean", "--yes"]);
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

    let out = sb.run(&["clean", "--yes"]);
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
fn dev_clean_prunes_stale_remote_tracking_refs_only_on_apply() {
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

    let dry = sb.run(&["clean"]);
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry.status.success(), "dry failed:\n{dry_out}");
    assert!(dry_out.contains("STALE remote-ref origin/gone-upstream — no longer exists on origin"));
    assert!(has_remote_ref(), "dry run must never prune remote refs");

    let apply = sb.run(&["clean", "--yes"]);
    assert!(apply.status.success());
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
    fs::create_dir_all(sb.main.join("target")).unwrap();
    fs::write(sb.main.join("target/build.bin"), b"build").unwrap();
    let old_profile = sb.tmp_root().join("appbook-chrome-1000009");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    // Finding 7: lsof prints partial output AND exits 1 -> must still fail closed!
    sb.write_stub("uname", "#!/bin/sh\nprintf 'Darwin\\n'\n");
    sb.write_stub("lsof", "#!/bin/sh\nprintf 'p1\\nn/tmp\\n'\nexit 1\n");

    let out = sb.run(&["clean", "--yes"]);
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

    let out = sb.run(&["clean", "--yes"]);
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

    let out = sb.run(&["clean", "--yes"]);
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
    let out = sb.run(&["clean", "--yes"]);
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

    let out = sb.run(&["clean", "--yes"]);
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
