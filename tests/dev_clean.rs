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

fn init_test_repo(root: &Path) -> (PathBuf, PathBuf) {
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

    (origin, main)
}

fn run_dev_with_env(
    cwd: &Path,
    stub_bin: &Path,
    home: &Path,
    chrome_cache: &Path,
    lock_dir: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    let base_path = std::env::var("PATH").unwrap_or_default();
    let path_env = format!("{}:{base_path}", stub_bin.display());
    let mut cmd = Command::new(repo_dev_script());
    cmd.current_dir(cwd)
        .args(args)
        .env("PATH", path_env)
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("APPBOOK_CHROME_CACHE_DIR", chrome_cache)
        .env("APPBOOK_LOCK_DIR", lock_dir)
        .env("APPBOOK_TMP_ROOT", home.join("tmp-root"))
        .env("APPBOOK_GATE_TMP", home.join("gate-tmp"))
        .env("APPBOOK_SHARED_TARGET_DIRS", home.join("shared-targets"))
        .env("APPBOOK_WORKTREES_DIR", home.join("worktrees"));
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.output().expect("failed to execute ./dev")
}

fn run_dev(
    cwd: &Path,
    stub_bin: &Path,
    home: &Path,
    chrome_cache: &Path,
    lock_dir: &Path,
    args: &[&str],
) -> Output {
    run_dev_with_env(cwd, stub_bin, home, chrome_cache, lock_dir, args, &[])
}

fn test_dirs(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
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
    (home, stub_bin, chrome_cache, lock_dir)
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
    let dir = tempfile::tempdir().unwrap();
    let out_no_args = Command::new(repo_dev_script())
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out_no_args.status.success());
    let text = String::from_utf8_lossy(&out_no_args.stdout);
    assert!(text.contains("./dev clean [--yes]"), "got: {text}");
    assert!(text.contains("./dev help"), "got: {text}");

    let out_help = Command::new(repo_dev_script())
        .current_dir(dir.path())
        .arg("help")
        .output()
        .unwrap();
    assert!(out_help.status.success());
    assert_eq!(out_no_args.stdout, out_help.stdout);

    let out_bad = Command::new(repo_dev_script())
        .current_dir(dir.path())
        .arg("does-not-exist")
        .output()
        .unwrap();
    assert_eq!(out_bad.status.code(), Some(2));
}

#[test]
fn dev_clean_end_to_end_dry_run_and_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let home = root.join("home");
    let stub_bin = root.join("bin");
    let chrome_cache = root.join("chrome-cache");
    let lock_dir = root.join("locks");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&stub_bin).unwrap();
    fs::create_dir_all(&chrome_cache).unwrap();
    fs::create_dir_all(&lock_dir).unwrap();

    // Main checkout gets a rebuildable target/.
    fs::create_dir_all(main.join("target")).unwrap();
    fs::write(main.join("target/main.bin"), vec![b'm'; 16_384]).unwrap();

    // 1. Merged + idle worktree (tip on origin/main) with its own target/.
    let wt_merged = root.join("wt-merged");
    run_git(
        &main,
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
    let wt_cherry = root.join("wt-cherry");
    run_git(
        &main,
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
    run_git(&main, &["cherry-pick", &cherry_sha]);
    run_git(&main, &["push", "origin", "main"]);

    // 3. Squash-merged worktree (tip matches gh merged PR #42, not ancestor, not cherry-clean).
    let wt_squash = root.join("wt-squash");
    run_git(
        &main,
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
    run_git(&main, &["branch", "br-copy-squash", &wt_squash_tip]);

    // 4. Standalone squash-merged branch (no worktree) + reused branch whose tip moved past PR.
    run_git(&main, &["checkout", "-b", "br-squash"]);
    fs::write(main.join("br_sq.txt"), "squash branch\n").unwrap();
    run_git(&main, &["add", "br_sq.txt"]);
    run_git(&main, &["commit", "-m", "br squash"]);
    let br_squash_tip = run_git(&main, &["rev-parse", "HEAD"]);
    run_git(&main, &["checkout", "main"]);

    run_git(&main, &["checkout", "-b", "br-reused"]);
    fs::write(main.join("reused1.txt"), "old\n").unwrap();
    run_git(&main, &["add", "reused1.txt"]);
    run_git(&main, &["commit", "-m", "reused old"]);
    let br_reused_old_tip = run_git(&main, &["rev-parse", "HEAD"]);
    fs::write(main.join("reused2.txt"), "new work\n").unwrap();
    run_git(&main, &["add", "reused2.txt"]);
    run_git(&main, &["commit", "-m", "reused new"]);
    run_git(&main, &["checkout", "main"]);

    // 5. Dirty worktree (2 uncommitted files: 1 modified tracked + 1 untracked).
    let wt_dirty = root.join("wt-dirty");
    run_git(
        &main,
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
    let wt_unmerged = root.join("wt-unmerged");
    run_git(
        &main,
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
    let wt_agent = root.join("dv-30");
    run_git(
        &main,
        &["worktree", "add", "-b", "dv-30", wt_agent.to_str().unwrap()],
    );
    fs::create_dir_all(wt_agent.join("target")).unwrap();
    fs::write(wt_agent.join("target/a.bin"), vec![b'a'; 8_192]).unwrap();

    // 8. Worktree with an active process whose cwd is inside it -> kept.
    let wt_busy = root.join("wt-busy");
    run_git(
        &main,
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
    let old_chrome = chrome_cache.join("131.0.6778.87");
    let pinned_chrome = chrome_cache.join("156.0.8078.4");
    fs::create_dir_all(&old_chrome).unwrap();
    fs::create_dir_all(&pinned_chrome).unwrap();
    fs::write(old_chrome.join("chrome"), vec![b'c'; 24_576]).unwrap();
    fs::write(pinned_chrome.join("chrome"), vec![b'p'; 24_576]).unwrap();

    // 10. Locks: one with dead PID, one with live PID (this test process).
    let dead_lock = lock_dir.join("stale.lock");
    let live_lock = lock_dir.join("active.lock");
    fs::create_dir_all(&dead_lock).unwrap();
    fs::create_dir_all(&live_lock).unwrap();
    fs::write(dead_lock.join("pid"), "99999999\n").unwrap();
    fs::write(live_lock.join("pid"), format!("{}\n", std::process::id())).unwrap();

    // Stub `gh` and `agent-fleet` on PATH.
    write_executable(
        &stub_bin.join("gh"),
        &format!(
            "#!/bin/sh\nprintf 'wt-squash\\t{wt_squash_tip}\\t42\\n'\nprintf 'br-squash\\t{br_squash_tip}\\t43\\n'\nprintf 'br-reused\\t{br_reused_old_tip}\\t44\\n'\n"
        ),
    );
    write_executable(
        &stub_bin.join("agent-fleet"),
        "#!/bin/sh\nprintf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\nprintf 'agent:host/appbook/dv-30 working 5m devin impl appbook-lead - task:appbook/30\\n'\n",
    );

    // ── Dry run ─────────────────────────────────────────────────────────────────────────────
    let dry = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean"],
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    let dry_err = String::from_utf8_lossy(&dry.stderr);
    assert!(
        dry.status.success(),
        "dry run failed:\nstdout:\n{dry_out}\nstderr:\n{dry_err}"
    );

    // Verify expected KEEP reasons.
    assert!(
        dry_out.contains(&format!("KEEP {} main checkout", main.display())),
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
        has("target", main.join("target").to_str().unwrap()),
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
        !has("worktree", main.to_str().unwrap()),
        "main checkout must never be stale"
    );

    // Dry run must change NOTHING on disk.
    assert!(wt_merged.exists());
    assert!(wt_cherry.exists());
    assert!(wt_squash.exists());
    assert!(branch_exists(&main, "br-squash"));
    assert!(main.join("target").exists());
    assert!(wt_unmerged.join("target").exists());
    assert!(old_chrome.exists());
    assert!(dead_lock.exists());

    // ── Apply (--yes) ───────────────────────────────────────────────────────────────────────
    let apply = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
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
    assert!(!branch_exists(&main, "wt-merged"));
    assert!(!branch_exists(&main, "wt-cherry"));
    assert!(!branch_exists(&main, "wt-squash"));
    assert!(!branch_exists(&main, "br-squash"));
    assert!(!branch_exists(&main, "br-copy-squash"));
    assert!(!main.join("target").exists());
    assert!(!wt_unmerged.join("target").exists());
    assert!(!old_chrome.exists());
    assert!(!dead_lock.exists());

    // Verify everything kept is still intact.
    assert!(main.exists());
    assert!(wt_dirty.exists());
    assert!(wt_dirty.join("untracked.txt").exists());
    assert!(branch_exists(&main, "wt-dirty"));
    assert!(wt_unmerged.exists());
    assert!(branch_exists(&main, "wt-unmerged"));
    assert!(wt_agent.exists());
    assert!(wt_agent.join("target").exists());
    assert!(branch_exists(&main, "dv-30"));
    assert!(wt_busy.exists());
    assert!(branch_exists(&main, "wt-busy"));
    assert!(branch_exists(&main, "br-reused"));
    assert!(pinned_chrome.exists());
    assert!(live_lock.exists());

    // Second dry run should report nothing stale.
    let second = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean"],
    );
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(second.status.success());
    assert!(
        second_out.contains("Nothing stale (0 B)."),
        "expected nothing stale after --yes:\n{second_out}"
    );
}

#[test]
fn dev_clean_skips_target_when_cargo_is_running_in_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let home = root.join("home");
    let stub_bin = root.join("bin");
    let chrome_cache = root.join("chrome-cache");
    let lock_dir = root.join("locks");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&stub_bin).unwrap();
    fs::create_dir_all(&chrome_cache).unwrap();
    fs::create_dir_all(&lock_dir).unwrap();
    fs::create_dir_all(main.join("target")).unwrap();
    fs::write(main.join("target/build.bin"), vec![b'b'; 8_192]).unwrap();

    write_executable(&stub_bin.join("gh"), "#!/bin/sh\nexit 0\n");
    write_executable(&stub_bin.join("agent-fleet"), "#!/bin/sh\nexit 0\n");

    // Spawn `sh` with argv[0] = "cargo" so `ps` reports a running `cargo` with cwd inside `main`.
    let _cargo_guard = KillOnDrop(
        Command::new("/bin/sh")
            .arg0("cargo")
            .args(["-c", "sleep 60; :"])
            .current_dir(&main)
            .spawn()
            .expect("failed to spawn fake cargo"),
    );

    let out = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "clean failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(&format!(
            "KEEP {}/target running cargo/rustc",
            main.display()
        )),
        "expected running cargo/rustc KEEP:\n{stdout}"
    );
    assert!(
        main.join("target").exists(),
        "target/ must not be deleted while cargo is running"
    );
}

#[test]
fn dev_clean_sweeps_old_browser_temp_and_keeps_held_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    let tmp_root = home.join("tmp-root");
    fs::create_dir_all(&tmp_root).unwrap();

    let old_profile = tmp_root.join("appbook-chrome-old");
    fs::create_dir_all(&old_profile).unwrap();
    fs::write(old_profile.join("Local State"), b"old").unwrap();
    age_tree(&old_profile, 2 * 86400);

    let old_chrome_file = tmp_root.join(".com.google.Chrome.old000");
    fs::write(&old_chrome_file, b"old").unwrap();
    age_tree(&old_chrome_file, 2 * 86400);

    let held_profile = tmp_root.join("appbook-chrome-held");
    fs::create_dir_all(&held_profile).unwrap();
    fs::write(held_profile.join("open-file"), b"held").unwrap();
    age_tree(&held_profile, 2 * 86400);
    let _held_open = fs::File::open(held_profile.join("open-file")).unwrap();

    let linked = tmp_root.join("appbook-chrome-linked");
    symlink(&held_profile, &linked).unwrap();

    let fresh_profile = tmp_root.join("appbook-chrome-fresh");
    fs::create_dir_all(&fresh_profile).unwrap();

    let dry = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean"],
    );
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
    assert!(old_profile.exists());
    assert!(old_chrome_file.exists());

    let apply = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "apply failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert!(!old_profile.exists(), "old browser profile was not removed");
    assert!(
        !old_chrome_file.exists(),
        "old browser temp file was not removed"
    );
    assert!(held_profile.exists(), "held browser profile must survive");
    assert!(linked.exists(), "symlinked entry must survive");
    assert!(fresh_profile.exists(), "fresh browser profile must survive");
}

#[test]
fn dev_clean_sweeps_idle_shared_targets_and_keeps_held_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    let shared = home.join("shared-targets");

    let idle = shared.join("wt-idle");
    fs::create_dir_all(idle.join("debug")).unwrap();
    fs::write(idle.join("debug/build.bin"), vec![b'i'; 4096]).unwrap();
    age_tree(&idle, 8 * 86400);

    let held = shared.join("wt-held");
    fs::create_dir_all(held.join("debug")).unwrap();
    fs::write(held.join("debug/open.o"), b"held").unwrap();
    age_tree(&held, 8 * 86400);
    let _held_build = KillOnDrop(
        Command::new("sleep")
            .arg("60")
            .env("CARGO_TARGET_DIR", &held)
            .current_dir(&main)
            .spawn()
            .expect("failed to spawn fake shared-target build"),
    );

    let fresh = shared.join("wt-fresh");
    fs::create_dir_all(fresh.join("debug")).unwrap();

    let out = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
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
    assert!(!idle.exists(), "idle shared target was not removed");
    assert!(held.exists(), "held shared target must survive");
    assert!(fresh.exists(), "fresh shared target must survive");
}

#[test]
fn dev_clean_discovers_project_named_shared_target_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    let discovered = home.join(".cache/appbook-cargo-target");
    fs::create_dir_all(discovered.join("debug")).unwrap();
    fs::write(discovered.join("debug/build.bin"), b"build").unwrap();
    age_tree(&discovered, 8 * 86400);
    let other = home.join(".cache/other-cargo-target");
    fs::create_dir_all(other.join("debug")).unwrap();
    age_tree(&other, 8 * 86400);

    let out = run_dev_with_env(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
        &[("APPBOOK_SHARED_TARGET_DIRS", "")],
    );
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
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    let gate = home.join("gate-tmp");
    fs::create_dir_all(&gate).unwrap();

    let stale = gate.join("gate.stale00");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("artifact"), b"stale").unwrap();
    age_tree(&stale, 2 * 86400);

    let held = gate.join("gate.held00");
    fs::create_dir_all(&held).unwrap();
    fs::write(held.join("artifact"), b"held").unwrap();
    age_tree(&held, 2 * 86400);
    let _held_open = fs::File::open(held.join("artifact")).unwrap();

    let dangling = gate.join("gate.dangle");
    fs::create_dir_all(&dangling).unwrap();
    let common = run_git(
        &main,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    fs::write(
        dangling.join(".git"),
        format!("gitdir: {common}/worktrees/missing\n"),
    )
    .unwrap();
    fs::write(dangling.join("artifact"), b"unknown").unwrap();
    age_tree(&dangling, 2 * 86400);

    let out = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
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
    assert!(!stale.exists(), "stale gate temp entry was not removed");
    assert!(held.exists(), "held gate temp entry must survive");
    assert!(dangling.exists(), "unverifiable git checkout must survive");
}

#[test]
fn dev_clean_keeps_unowned_entries_in_the_legacy_gate_tmp_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    let gate = home.join(".cache/gate-tmp");
    let unknown = gate.join("gate.unknown");
    fs::create_dir_all(&unknown).unwrap();
    fs::write(unknown.join("artifact"), b"not ours to judge").unwrap();
    age_tree(&unknown, 2 * 86400);
    let out = run_dev_with_env(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
        &[("APPBOOK_GATE_TMP", "")],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "clean failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("KEEP {} ownership unknown", unknown.display())),
        "missing ownership KEEP:\n{stdout}"
    );
    assert!(unknown.exists(), "an unowned gate-tmp entry was removed");
}

#[test]
fn dev_clean_prunes_stale_remote_tracking_refs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);

    run_git(&main, &["checkout", "-b", "gone-upstream"]);
    fs::write(main.join("gone.txt"), "gone\n").unwrap();
    run_git(&main, &["add", "gone.txt"]);
    run_git(&main, &["commit", "-m", "gone upstream"]);
    run_git(&main, &["push", "-u", "origin", "gone-upstream"]);
    run_git(&main, &["checkout", "main"]);
    run_git(&main, &["branch", "-D", "gone-upstream"]);
    run_git(&_origin, &["branch", "-D", "gone-upstream"]);

    let dry = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean"],
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry.status.success(),
        "dry failed:\n{dry_out}\n{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        dry_out.contains(
            "STALE remote-refs origin — 1 remote-tracking refs no longer exist on origin"
        ),
        "missing remote ref plan:\n{dry_out}"
    );

    let apply = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
    let apply_out = String::from_utf8_lossy(&apply.stdout);
    assert!(
        apply.status.success(),
        "apply failed:\n{apply_out}\n{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let still_there = Command::new("git")
        .current_dir(&main)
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
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
    let (home, stub_bin, chrome_cache, lock_dir) = test_dirs(&root);
    write_executable(
        &stub_bin.join("agent-fleet"),
        "#!/bin/sh\nprintf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\nprintf 'agent:host/appbook/dv-live working 5m devin impl appbook-lead - task:appbook/1\\n'\n",
    );

    let worktrees = home.join("worktrees");
    fs::create_dir_all(&worktrees).unwrap();
    let gone_tree = worktrees.join("dv-gone");
    let live_tree = worktrees.join("dv-live");
    fs::create_dir_all(&gone_tree).unwrap();
    fs::create_dir_all(&live_tree).unwrap();
    let mut gone_child = Command::new("sleep")
        .arg("60")
        .current_dir(&gone_tree)
        .spawn()
        .unwrap();
    let live_child = Command::new("sleep")
        .arg("60")
        .current_dir(&live_tree)
        .spawn()
        .unwrap();
    let mut argv_child = Command::new("/bin/sh")
        .args([
            "-c",
            "sleep 60",
            "sh",
            worktrees.join("dv-argv").to_str().unwrap(),
        ])
        .spawn()
        .unwrap();
    let _live_guard = KillOnDrop(live_child);
    fs::remove_dir_all(&gone_tree).unwrap();
    fs::remove_dir_all(&live_tree).unwrap();

    let recent = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean"],
    );
    let recent_out = String::from_utf8_lossy(&recent.stdout);
    assert!(recent.status.success());
    assert!(
        recent_out.contains("too recent to retire safely"),
        "missing young-process KEEP:\n{recent_out}"
    );
    assert!(pid_alive(gone_child.id()));

    let apply = run_dev_with_env(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
        &[("APPBOOK_GHOST_MIN_AGE", "0")],
    );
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
fn dev_clean_detached_worktrees_merged_vs_unmerged() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (_origin, main) = init_test_repo(&root);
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

    let wt_det_merged = root.join("wt-det-merged");
    run_git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            wt_det_merged.to_str().unwrap(),
        ],
    );

    let wt_det_unmerged = root.join("wt-det-unmerged");
    run_git(
        &main,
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

    let out = run_dev(
        &main,
        &stub_bin,
        &home,
        &chrome_cache,
        &lock_dir,
        &["clean", "--yes"],
    );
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
