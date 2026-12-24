# Contributing

Issues and pull requests are welcome. For a large change, open an issue first so we can agree
on the shape before you write it.

## Set up

Install stable Rust. Then clone and build the repository:

```sh
git clone https://github.com/kirmalyshev/appbook
cd appbook
cargo build
```

The test suite uses a pinned Chromium build. `appbook thumbs` downloads that browser the first
time that a test or command needs it.

## Build, test, lint

Run all three before every commit. CI runs all three on Linux. CI runs clippy, build, and tests
on macOS.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Run the demo before a change that affects rendering or the full flow:

```sh
cargo run -- examples/mealmark/product/appbook/appbook.yaml
```

The demo writes generated files under `examples/mealmark/product/appbook/book/`. Product data
for a real app belongs in that app's own project, never in this repository.

## Code map

One crate provides one library and one binary. The CLI dispatches in `src/main.rs`.

| File | What |
|---|---|
| `src/project.rs` | Locates the product project and its `product/appbook/` data folder. |
| `src/run.rs` | Runs interview, fetch, thumbnails, and book generation. |
| `src/spec.rs` | Defines the `appbook.yaml` schema, questions, and missing answers. |
| `src/detect.rs` | Detects the product kind and selected design-book parts. |
| `src/interview.rs` | Runs the terminal interview. |
| `src/store.rs` | Fetches public App Store listings and reviews. |
| `src/books.rs` | Generates `design.html` (including Compare + side panel) and the `compare.html` redirect stub. |
| `src/thumbs.rs` | Captures boards and public pages in one Chromium process. |
| `src/skill.rs` | Installs the Claude Code skill. |
| `skill/SKILL.md` | Runs the interview in conversation through the CLI. |
| `tests/` | Tests that exercise the library, the binary, or Chromium. |

## Conventions

- Keep product-specific answers, boards, captures, names, and secrets out of `src/` and
  `skill/`. The fictional fixture in `examples/mealmark/` is the only demo content.
- Add a question in `QUESTIONS` or `COMPETITOR_QUESTIONS` in `src/spec.rs`, then add its field
  to the schema. The interview, the missing list, and the skill use the same data.
- Escape every value that reaches HTML. The tests reject raw competitor markup.
- Keep the interview incremental. An explicit answer, including an empty value or `false`,
  wins over detection. Do not write detection results back to `appbook.yaml`.
- Keep generated output out of git. `book/` and `store/` are regenerated output.
- This repository is public. Do not add hostnames, user names, home paths, tokens, private
  project names, or private product data to code, docs, tests, commit messages, or pull
  requests.

## Pull requests

Branch from `main` and open the pull request against `main`. Keep it to one change. The pull
request body states:

- What changed and why, and the issue it closes.
- The checks that ran and their results.
- What you did not verify, such as macOS behavior when you tested on Linux.

## CI and supply-chain checks

`.github/workflows/rust.yml` checks formatting, clippy, build, and tests on Linux. It checks
clippy, build, and tests on macOS.

`.github/workflows/safety.yml` scans the full git history with gitleaks. It also runs
cargo-deny for RustSec advisories, crate bans, licenses, and dependency sources. CI must be
green before a pull request merges.
