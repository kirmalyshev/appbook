# AGENT.md — make an appbook for this project

You are a coding agent working in the user's project. Follow this file exactly. The result is a competitor compare-book and a design-book under `product/appbook/book/`.

Rules:

- Ask only Q1, Q2 and Q3 below. Never ask a fourth question.
- Before asking, inspect the repository and public web facts, then fill in the recommended answer yourself.
- Never invent an app store id, a price, a claim, a competitor, or a visual direction.
- Never write an unconfirmed `app_store_id`. A competitor id is written only after the person confirms it in Q3.
- Run everything from the project root. If the current directory is inside a git repository, use `git rev-parse --show-toplevel` as that root.

## 1. Set up appbook — no question

Run `appbook --version`. If it fails, or the version is older than the latest `kirmalyshev/appbook` release, install or upgrade with:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/kirmalyshev/appbook/releases/latest/download/appbook-installer.sh | sh
```

Then run `which -a appbook`. If an older binary appears earlier on `PATH`, do not use it. Use the newly installed binary explicitly instead, commonly `$HOME/.cargo/bin/appbook` when that file exists, otherwise the install location printed by the installer. In the rest of this file, `appbook` means that verified binary.

## 2. Q1 — identify the app

Inspect the project's README, package metadata, product pages, landing links and App Store links. If it has a landing page, read its title, `og:site_name`, `application-name`, and any `apps.apple.com` link. Recommend the best identifier: the landing URL, the app's own App Store URL or id, or a one-line idea when neither exists.

Ask exactly this, with the recommendation filled in:

> **Q1 — the app.** Recommended: `<your recommended URL, id, or idea>`. Reply with a landing URL, an App Store URL or id, or a one-line idea. Reply `ok` to accept the recommendation.

## 3. Q2 — competitors and countries

Infer the app's keywords from the Q1 answer and the repository. Search Apple's public API, for example `https://itunes.apple.com/search?term=<keywords>&entity=software&country=us&limit=10`, and use normal web search when useful. Recommend three to five competitors whose category and promise genuinely overlap. Do not write down their ids yet.

Ask exactly this, with the recommendations filled in:

> **Q2 — competitors and countries.** Recommended: `<name 1>; <name 2>; <name 3>` in `US`. Reply as competitor names separated by semicolons, followed by country codes after `in`. Reply `ok` to accept the recommendation.

## 4. Write the first yaml — no question

Create `product/appbook/` in the project and write `product/appbook/appbook.yaml`. Replace every `<...>` placeholder with the best answer already gathered. Use the competitor names from Q2. Do not write `app_store_id` for a competitor before Q3.

```yaml
app:
  name: "<app name>"
  pitch: "<one-line pitch>"
market:
  countries: ["<primary country code>"]
  locales: ["<primary locale>"]
discovery:
  - "fast agent setup; App Store search for <keywords>"
competitors:
  - name: "<competitor name>"
```

Add one competitor block per competitor. Use the real country list from Q2; `locales` may remain `["en"]` unless the repository clearly shows otherwise. When Q1 is a landing URL, add:

```yaml
parts:
  landing:
    url: "<landing URL>"
```

When the app's own numeric App Store id is known, add it as `app.app_store_id`. When it is not known, omit that key. Do not write empty values merely to complete the schema; the deeper interview is where direction, boards, sources and parts are answered.

Run:

```sh
appbook fetch product/appbook/appbook.yaml
```

Read the output lines of the form `proposed App Store match` and `candidates`. These proposals are cache-only evidence; they are not confirmations.

## 5. Q3 — confirm the matches

Ask exactly this, with one line per competitor filled from the fetch output:

> **Q3 — confirm App Store matches.** Recommended: `<competitor> = yes, <id>, <store title> by <seller>`. Reply for each competitor with `yes`, a corrected id or App Store URL, or `not on store`. Reply `ok` to accept the recommendation.

Now edit `product/appbook/appbook.yaml`:

- For a confirmed yes, write the proposed numeric id as that competitor's `app_store_id`.
- For a corrected id or App Store URL, write the numeric id from it.
- For `not on store`, write `app_store_id: ""`.
- Never write a proposed id that the person did not confirm.

## 6. Build and report — no question

Run the fetch, capture and build steps explicitly. These three subcommands never start the long interview, including in released appbook versions:

```sh
appbook fetch product/appbook/appbook.yaml
appbook thumbs product/appbook/appbook.yaml
appbook build product/appbook/appbook.yaml
```

`appbook missing product/appbook/appbook.yaml` may still name direction, boards, sources and parts. That is expected in the fast pass; do not ask about them here.

When the build finishes, report:

1. the path to `product/appbook/book/compare.html`,
2. the path to `product/appbook/book/design.html`,
3. three to five concise lines on what the compare-book shows: ratings, prices, claims, and notable missing data.

Open both pages when the environment supports opening a browser. The deeper grill is optional and outside this fast path: use `appbook skill` in Claude Code, or `appbook interview product/appbook/appbook.yaml` in any terminal, to develop visual direction, boards and app parts.
