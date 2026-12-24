# ONBOARDING.md — make an appbook for this project

You are a coding agent. The person gave you this repository's link and said what they want: an appbook for their project, their site URL, or an idea. Follow this file exactly. The result is `product/appbook/book/design.html` (with the Compare part at `design.html#part=compare`, and `compare.html` as a short redirect).

If the person gave a site URL, use it as the Q1 recommendation. If they gave a one-line idea, use the idea. If they gave neither, inspect the current project.

Rules:

- Ask only Q1, Q2 and Q3 below. Never ask a fourth question, and never ask the person to pick a setup option in the middle of the questions.
- Before asking, inspect the repository and public web facts, then fill in the recommended answer yourself.
- Never invent an app store id, a price, a claim, a competitor, or a visual direction.
- Never write an unconfirmed `app_store_id`. A competitor id is written only after the person confirms it in Q3.
- Run everything from the project root. If the current directory is inside a git repository, use `git rev-parse --show-toplevel` as that root.

## 0. Check your data tools — no question

Before any question, find out what can reach the data. Check all of these yourself:

1. **Shell network.** Run `curl -s -o /dev/null -w '%{http_code}' --max-time 10 <url>` for `https://itunes.apple.com/lookup?id=284882215`, `https://storage.googleapis.com/` and the landing URL, if there is one. Any HTTP code means the host is reachable; `000` means it is blocked.
2. **Your own tools.** Do you have web fetch, web search, or a browser that can take screenshots?
3. **The person's free connectors.** Is a browser connector (Claude in Chrome, a built-in browser), a link to their own computer, or computer use already connected? Use only what is already connected and free. Never ask for a paid key or a new account.

Tell the person the result in one line, for example `Data: shell net blocked; web fetch yes; browser no -> agent mode.` Then choose the mode yourself:

- **Full mode:** the shell reaches `itunes.apple.com`. Continue with step 1.
- **Agent mode:** the shell cannot reach Apple, but your own web fetch can. Use your own tools for every lookup in Q1–Q3: Apple's API URLs below, the App Store pages, and each site's pricing page. Save the raw files into `product/appbook/import/` using these exact names so `appbook fetch --import product/appbook/import product/appbook/appbook.yaml` populates the store and landing cache with no network:
  - `lookup-<id>-<cc>.json`: raw `https://itunes.apple.com/lookup?id=<id>&country=<cc>` JSON
  - `search-<cc>-*.json`: raw `https://itunes.apple.com/search?term=...&entity=software&country=<cc>` (or `entity=macSoftware`) JSON for `proposed App Store match` lines
  - `reviews-<id>-<cc>.json`: optional raw customer-reviews RSS JSON
  - `landing-<host>/*.png|jpg`: optional landing screenshots captured with a browser tool
  In step 4, write each competitor's `url` and `prices` from what you read. Image URLs on `*.mzstatic.com` that cannot be downloaded are listed as missing, not fatal; the book still shows ratings, prices, descriptions and reviews.
- **No data:** neither the shell nor your tools reach Apple or the landing page. Stop before Q1. Name the blocked hosts (`itunes.apple.com`, `*.mzstatic.com`, `storage.googleapis.com` and the landing host). Then say the person can allow them in the agent's network settings, or send the same request to an agent on their own computer, such as Claude Code.

Free data sources, in this order:

| Source | Use it for |
|---|---|
| `https://itunes.apple.com/search?term=<words>&entity=software&country=<cc>` and `/lookup?id=<id>&country=<cc>` | App Store matches, prices, ratings, descriptions |
| `https://apps.apple.com/<cc>/app/id<id>` | the store page, when the API is blocked |
| The app's and each competitor's own site | pricing, features and the landing screenshot |
| Meta Ad Library and Google Ads Transparency | competitor ads (`sources.creatives`) |
| Product Hunt, MacUpdate, Setapp, Reddit | apps that are not on the App Store |
| Normal web search | everything else |

## 1. Set up appbook — no question

Always use a released binary, even when the person linked a branch or a fork of this repository. Never build appbook from source.

Run `appbook --version`. If it fails, or the version is older than the latest `kirmalyshev/appbook` release, install or upgrade with:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/kirmalyshev/appbook/releases/latest/download/appbook-installer.sh | sh
```

If the `curl | sh` installer is blocked, download `appbook-<target>.tar.xz` and its `.sha256` file from the latest release assets, check the checksum, and unpack the binary into `$HOME/.local/bin`. The targets are `aarch64-apple-darwin`, `x86_64-apple-darwin` and `x86_64-unknown-linux-gnu`.

Then run `which -a appbook`. If an older binary appears earlier on `PATH`, do not use it. Use the newly installed binary explicitly instead, commonly `$HOME/.cargo/bin/appbook` when that file exists, otherwise the install location printed by the installer. In the rest of this file, `appbook` means that verified binary.

## 2. Q1 — identify the app

Inspect the project's README, package metadata, product pages, landing links and App Store links. If it has a landing page, read its title, `og:site_name`, `application-name`, and any `apps.apple.com` link. Recommend the best identifier: the landing URL, the app's own App Store URL or id, or a one-line idea when neither exists.

Ask exactly this, with the recommendation filled in:

> **Q1 — the app.** Recommended: `<your recommended URL, id, or idea>`. Reply with a landing URL, an App Store URL or id, or a one-line idea. Reply `ok` to accept the recommendation.

## 3. Q2 — competitors and countries

Infer two to five App Store keyword phrases from the Q1 answer and the repository, and infer the country recommendation. Before asking, create or update `product/appbook/appbook.yaml` with the facts already known: `app.name`, `app.pitch`, those phrases as `app.keywords`, and the country recommendation in `market.countries`. Then run `appbook discover product/appbook/appbook.yaml`: it searches every keyword in every country across the iOS and Mac App Stores, reads the category top charts, and prints ranked candidates without writing anything to yaml. Use those candidates plus normal web search for site-only apps. Recommend three to five competitors whose category and promise genuinely overlap. A competitor that is sold only from its own site, such as a direct-download Mac app or a plugin, is a valid competitor. Do not write down their ids yet.

Ask exactly this, with the recommendations filled in:

> **Q2 — competitors and countries.** Recommended: `<name 1>; <name 2>; <name 3>` in `US`. Reply as competitor names separated by semicolons, followed by country codes after `in`. Reply `ok` to accept the recommendation.

## 4. Write the first yaml — no question

Create `product/appbook/` in the project and write `product/appbook/appbook.yaml`, or complete the seed already written before Q2. Replace every `<...>` placeholder with the best answer already gathered. Use the competitor names from Q2. Do not write `app_store_id` for a competitor before Q3.

```yaml
app:
  name: "<app name>"
  pitch: "<one-line pitch>"
  keywords: ["<app store keyword phrase>", "<another keyword phrase>"]
market:
  countries: ["<primary country code>"]
  locales: ["<primary locale>"]
discovery:
  - "fast agent setup; appbook discover for <keywords>"
competitors:
  - name: "<competitor name>"
    url: ["<competitor website>"]
    prices: ["<price as shown on its site, e.g. €79/yr>"]
```

Add one competitor block per competitor, with its own website and the prices shown there. Write only prices you read on a page; leave `prices` out when you found none. Use the real country list from Q2; `locales` may remain `["en"]` unless the repository clearly shows otherwise. When Q1 is a landing URL, add:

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

> **Q3 — confirm App Store matches.** Recommended: `<competitor> = yes, <id>, <store title> by <seller>` (or `<competitor> = not on store, site <url>`). Reply for each competitor with `yes`, a corrected id or App Store URL, or `not on store`. Reply `ok` to accept the recommendation.

Now edit `product/appbook/appbook.yaml`:

- For a confirmed yes, write the proposed numeric id as that competitor's `app_store_id`.
- For a corrected id or App Store URL, write the numeric id from it.
- For `not on store`, write `app_store_id: ""`. Keep its `url` and `prices`: `appbook thumbs` captures its website and the book shows those prices.
- Never write a proposed id that the person did not confirm.

## 6. Build and report — no question

In agent mode, import the files you saved and build without running `appbook thumbs` when the shell cannot reach the hosts:

```sh
appbook fetch --import product/appbook/import product/appbook/appbook.yaml
appbook build product/appbook/appbook.yaml
```

In full mode, run the fetch, capture and build steps explicitly. These three subcommands never start the long interview, including in released appbook versions:

```sh
appbook fetch product/appbook/appbook.yaml
appbook thumbs product/appbook/appbook.yaml
appbook build product/appbook/appbook.yaml
```

`appbook missing product/appbook/appbook.yaml` may still name direction, boards, sources and parts. That is expected in the fast pass; do not ask about them here.

When the build finishes, report:

1. the path to `product/appbook/book/design.html` (and `product/appbook/book/design.html#part=compare` for the competitor comparison),
2. three to five concise lines on what the Compare part shows: ratings, prices, claims, and notable missing data.

Open `design.html` when the environment supports opening a browser. The deeper grill is optional and outside this fast path: use `appbook skill` in Claude Code, or `appbook interview product/appbook/appbook.yaml` in any terminal, to develop visual direction, boards and app parts.
