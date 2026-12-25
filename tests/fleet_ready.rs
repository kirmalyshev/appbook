#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to start: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn ready_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".agent-fleet/ready.sh")
}

fn wait_ok(child: std::process::Child, label: &str) -> Output {
    child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("{label} did not finish: {e}"))
}

#[test]
fn ready_prepares_throwaway_worktrees_and_serializes_exact_path_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"readyprobe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn readyprobe() {}\n").unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    run_git(&repo, &["config", "user.name", "Test User"]);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);

    let w1 = root.join("w1");
    let w2 = root.join("w2");
    run_git(
        &repo,
        &["worktree", "add", "--detach", w1.to_str().unwrap()],
    );
    run_git(
        &repo,
        &["worktree", "add", "--detach", w2.to_str().unwrap()],
    );

    let agy = root.join("agy-settings.json");
    let claude = root.join("claude.json");
    fs::write(&agy, "{\"trustedWorkspaces\":[]}\n").unwrap();
    fs::write(&claude, "{}\n").unwrap();
    let cargo_home = root.join("cargo-home");

    let spawn = |tree: &Path| {
        let mut cmd = Command::new(ready_script());
        cmd.arg(tree)
            .env("APPBOOK_AGY_SETTINGS", &agy)
            .env("CLAUDE_JSON", &claude)
            .env("CARGO_HOME", &cargo_home);
        cmd.spawn().expect("ready.sh failed to start")
    };
    let first = spawn(&w1);
    let second = spawn(&w2);
    let first_out = wait_ok(first, "first ready.sh");
    let second_out = wait_ok(second, "second ready.sh");
    for (label, out) in [("first", &first_out), ("second", &second_out)] {
        assert!(
            out.status.success(),
            "{label} ready.sh failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let agy_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&agy).unwrap()).expect("agy settings are not valid JSON");
    let trusted = agy_json["trustedWorkspaces"].as_array().unwrap();
    for tree in [&w1, &w2] {
        assert!(trusted
            .iter()
            .any(|v| v.as_str() == Some(tree.to_str().unwrap())));
    }

    let claude_json: serde_json::Value = serde_json::from_slice(&fs::read(&claude).unwrap())
        .expect("claude settings are not valid JSON");
    for tree in [&w1, &w2] {
        assert_eq!(
            claude_json["projects"][tree.to_str().unwrap()]["hasTrustDialogAccepted"],
            true
        );
    }
}
