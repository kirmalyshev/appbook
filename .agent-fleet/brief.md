# appbook — new repo kirmalyshev/appbook (PRIVATE), Kirill 27 Nov 14:31

Kirill's ask (brand references redacted): "Build a new repo with skill and CLI that would ask the person about the competitors
(where to find info about them), the market for AppStore, the visual direction - and build comparable
compare-book and design-book pages".

## Goal
A reusable tool for ANY app:
1. CLI `appbook` + a Claude Code skill (`skill/SKILL.md`) that interviews the person:
   - competitors: names, App Store ids/URLs, where to find info (store pages, sites, screenshots, reviews, ads libs)
   - App Store market: category, countries/locales, price points, audience
   - visual direction: references, mood, colours, type, what to avoid
   Answers saved to one file (`appbook.yaml`) so re-runs are incremental.
2. Builds from that:
   - **compare-book**: competitors side by side (store screenshots, onboarding/paywall captures, prices, claims)
   - **design-book**: boards per screen, sections, thumbnails, fast incremental `thumbs` in one Chromium.

## Reference implementation (read, do not modify)
The reference implementation checkout named in the original task: copy its patterns, strip all product copy, brand,
user data, secrets, keys and PII.

## Rules
- Repo stays PRIVATE. Do not change visibility. No publishing anywhere.
- Small PRs into kirmalyshev/appbook main. Never merge: self-review, then stop at READY and report it to your lead
  (`agent-fleet tell <lead> READY <ref> "<head sha> + one line"`); the lead merges with `agent-fleet merge`.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must be green before READY (the merge gate runs them once, in a fresh worktree).
- Prove it: run the full flow end to end on a sample (e.g. a fully answered sample fixture) and report
  timings + a screenshot path of both books.
- Keep it simple: one language for CLI + generator (pick what's fastest to ship; Rust reuse or bun/TS both OK).
- Report OPEN / MERGED / DONE to coordinator with `agent-fleet tell coordinator ...`. Questions for Kirill go to
  the coordinator, with options and before/after or sample images.
