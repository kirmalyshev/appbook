use std::fs;

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

#[test]
fn install_smoke_accepts_dist_calls_and_manual_dispatch() {
    let workflow = read(".github/workflows/install-smoke.yml");
    for needle in [
        "  workflow_dispatch:\n",
        "  workflow_call:\n",
        "    inputs:\n      plan:\n        required: true\n        type: string\n",
        "permissions:\n  contents: read\n",
    ] {
        assert!(workflow.contains(needle), "missing {needle:?}");
    }
}

#[test]
fn pull_request_smoke_stays_local_and_release_matrix_covers_caller_events() {
    let workflow = read(".github/workflows/install-smoke.yml");
    assert_eq!(
        workflow
            .matches("if: github.event_name == 'pull_request'")
            .count(),
        2
    );
    assert!(workflow
        .contains("  smoke-published-release:\n    if: github.event_name != 'pull_request'\n"));
    assert!(workflow.contains("os: [ubuntu-latest, macos-15, macos-15-intel]"));
    assert!(workflow.contains("APPBOOK_DOWNLOAD_URL: file://${{ github.workspace }}/distrib"));
}

#[test]
fn dist_release_calls_install_smoke_after_announce() {
    let dist = read("dist-workspace.toml");
    assert!(dist.contains("post-announce-jobs = [\"./install-smoke\"]"));

    let release = read(".github/workflows/release.yml");
    assert!(release.contains(
        "  custom-install-smoke:\n    needs:\n      - plan\n      - announce\n    uses: $/.github/workflows/install-smoke.yml\n    with:\n      plan: ${{ needs.plan.outputs.val }}\n    secrets: inherit\n"
    ));
    let announce = release.find("\n  announce:\n").unwrap();
    let smoke = release.find("\n  custom-install-smoke:\n").unwrap();
    assert!(announce < smoke, "install smoke must follow announce");
}
