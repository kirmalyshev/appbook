use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("run {program} {args:?}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git(dir: &Path, args: &[&str]) -> Output {
    run(dir, "git", args)
}

#[test]
fn merge_gate_fetches_an_unseen_head_before_checking_it_out() {
    let tmp = tempfile::tempdir().unwrap();
    let seed = tmp.path().join("seed");
    let origin = tmp.path().join("origin.git");
    let clone = tmp.path().join("clone");
    fs::create_dir(&seed).unwrap();

    git(&seed, &["init", "-q", "-b", "main"]);
    git(&seed, &["config", "user.email", "test@example.com"]);
    git(&seed, &["config", "user.name", "Test"]);
    fs::write(seed.join("README"), "one\n").unwrap();
    git(&seed, &["add", "README"]);
    git(&seed, &["commit", "-qm", "one"]);

    git(
        tmp.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "origin", "HEAD:main"]);
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );

    fs::write(seed.join("README"), "two\n").unwrap();
    git(&seed, &["add", "README"]);
    git(&seed, &["commit", "-qm", "two"]);
    let sha = String::from_utf8(git(&seed, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();
    git(&seed, &["push", "-q", "origin", "HEAD:main"]);

    let missing = Command::new("git")
        .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(!missing.status.success(), "clone unexpectedly knows {sha}");

    let bin = tmp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        "#!/bin/sh\nprintf '%s|%s\\n' \"$PWD\" \"$*\" >> \"$APPBOOK_TEST_CARGO_LOG\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let log = tmp.path().join("cargo.log");
    let gate_tmp = tmp.path().join("gate-tmp");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let gate = Path::new(env!("CARGO_MANIFEST_DIR")).join(".agent-fleet/merge-gate.sh");
    let output = Command::new("sh")
        .arg(gate)
        .arg(&sha)
        .current_dir(&clone)
        .env("PATH", path)
        .env("APPBOOK_TEST_CARGO_LOG", &log)
        .env("APPBOOK_GATE_TMP", &gate_tmp)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "merge gate failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    git(&clone, &["cat-file", "-e", &format!("{sha}^{{commit}}")]);
    let log = fs::read_to_string(log).unwrap();
    let worktree = Path::new(log.lines().next().unwrap().split('|').next().unwrap());
    assert!(
        worktree.starts_with(&gate_tmp),
        "worktree {} is not under gate tmp {}",
        worktree.display(),
        gate_tmp.display()
    );
    assert!(
        !worktree.exists(),
        "merge gate left worktree {}",
        worktree.display()
    );
    let calls: Vec<_> = log
        .lines()
        .map(|line| line.rsplit('|').next().unwrap())
        .collect();
    assert_eq!(
        calls,
        vec!["fmt --check", "clippy --all-targets -- -D warnings", "test"]
    );
}
