# appbook — kirmalyshev/appbook (public)

A public repository for the Rust `appbook` CLI and the Claude Code skill. The CLI is built; work here is incremental fixes and features.

## Rules

- No private names, hosts, paths, secrets, keys or user data in code, tests, PRs, issues or pictures.
- Small PRs into `main`. Never merge: when ready, report `agent-fleet tell appbook READY <ref> "<head sha> + one line"` and stop. The lead merges only after an independent review.
- Before READY: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are green. Heavy runs go through `agent-fleet run --heavy -- ...`.
- Agents never run `./dev clean` on a real checkout; the host sweep is the exception.
- Report OPEN / MERGED / DONE to the coordinator. Questions for Kirill go to the coordinator, with options and before/after or sample images.
