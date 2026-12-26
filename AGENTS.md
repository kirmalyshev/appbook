# AGENTS.md — appbook

**Making an appbook for your own app? Read [`ONBOARDING.md`](ONBOARDING.md) instead.** This file is for working on appbook itself.

A CLI (`src/`) and a Claude Code skill (`skill/`) that interview a person about an App Store app (competitors and
where to find info on them, the market, the visual direction) into ONE file, `appbook.yaml`, and build `book/design.html`
(the filterable app parts, including Compare with its side panel) plus a short `book/compare.html` redirect.

- **Runtime:** one Rust binary. `cargo install --path .` installs `appbook`; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are the checks. `appbook thumbs` uses `APPBOOK_CHROME` or the pinned Chrome for Testing build, downloaded on first run on supported desktops. linux-arm64 has no Chrome for Testing build and uses a system `chromium`/`google-chrome` on PATH, or `APPBOOK_CHROME`.
- **Explicit state machines:** three or more states live in one value with named states and one transition table; every writer checks the table and refuses a move it does not list; data of one state lives on that state; a transition has no side effects; a late event of an older attempt is refused; independent flags stay separate booleans. Applies when you add or change such state (a status column, a run, a multi-step flow). Falsified by an unlisted or late move that succeeds, or two fields that can contradict each other. See `tests/statemachine_example.rs`.
- **Product data lives in the product's project, never here.** `appbook` run from a project writes to
  `<project>/product/appbook/` (`src/project.rs`); it exits 2 rather than write inside this repo. An explicit yaml path still works.
- **appbook.yaml is the only input.** Every command reads it; nothing else holds an answer. `appbook <url|idea>` is the non-interactive quickstart: it seeds only the minimal missing yaml fields, skips the interview, builds both books, and opens `design.html` when a display exists. The interview asks only
  what `missing` names, so a re-run is incremental. Detection (`src/detect.rs`) infers the product kind from cached
  store/landing signals and fills only absent parts; explicit `parts.<x>` objects or `false` always win, and detection
  is never written back to yaml.
- **book/ and store/ are output and gitignored.** Store listings, board captures and both pages are regenerated, never committed.
- **No app-specific content in `src/` or `skill/`.** An app's answers and boards live next to its own appbook.yaml;
  `examples/mealmark/` is the fictional demo fixture, in the #12 layout, run by explicit path (`locate` refuses inside this repo).
- **No secrets, no keys.** Store data comes from Apple's public lookup API; nothing here logs in anywhere.

| Where | What |
|---|---|
| `dev`, `scripts/dev.sh` | POSIX dev wrapper: `./dev clean` immediately cleans stale worktrees (via `agent-fleet retire --worktree`), merged branches (`git branch -D` after `refs/remotes/origin/main` ancestor or merged-PR proof + tip recheck), rebuildable `target/` dirs and idle shared cargo targets (with cargo marker and no `.git` or worktree below), unpinned Chrome builds (keeping every registered worktree's pin), old appbook temp files, stale remote-tracking refs (`git branch -d -r`; fleet sweeps keep refs not proven merged and print their last-seen sha, while manual runs still remove them), and dead locks; names (never stops/deletes) leftover processes, cache checkouts, and non-worktree gate-tmp entries. The fleet sweep calls `scripts/dev.sh clean`; its daily run leaves `target/` in place, while pressure and manual runs remove rebuildable targets. `./dev ls` is read-only and lists what clean would remove outside worktrees and branches |
| `src/` | the CLI and the generators |
| `skill/` | the Claude Code skill that runs the interview in conversation |
| `examples/` | demo fixtures (`mealmark/`: fictional answers, small stand-in media, and seven sample boards, with the paywall in English and German language folders) |
| `.agent-fleet/` | fleet config: profiles + routing rules, `ready.sh` (installs, trusts the worktree for agy and claude), the worker brief, the merge gate |
| `.claude/settings.json` | one PostToolUse hook delivers fleet mail at an agent's next tool call, and does nothing without `agent-fleet` |
