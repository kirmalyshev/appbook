#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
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

fn run_dev(
    cwd: &Path,
    stub_bin: &Path,
    home: &Path,
    chrome_cache: &Path,
    lock_dir: &Path,
    args: &[&str],
) -> Output {
    let base_path = std::env::var("PATH").unwrap_or_default();
    let path_env = format!("{}:{base_path}", stub_bin.display());
    Command::new(repo_dev_script())
        .current_dir(cwd)
        .args(args)
        .env("PATH", path_env)
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("APPBOOK_CHROME_CACHE_DIR", chrome_cache)
        .env("APPBOOK_LOCK_DIR", lock_dir)
        .output()
        .expect("failed to execute ./dev")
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
        "#!/bin/sh\nprintf 'AGENT STATE STUCK FOR KIND ROLE LEAD PENDING TASK\\n'\nprintf 'agent:Krew.local/eait/dv-30 working 5m devin impl appbook-lead - task:appbook/30\\n'\n",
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
