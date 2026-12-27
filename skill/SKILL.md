---
name: appbook
description: Grill the person about an App Store app (competitors and where to find info about them, the App Store market, the visual direction) into appbook.yaml, then build design.html (Landing, Mobile, Web, Desktop, Store, Compare with side panel, Reference, optional Icons and Design system). USE WHEN appbook, compare-book, design-book, competitor book, "research my competitors for the App Store", "build a design book for my app". NOT FOR writing the boards themselves or App Store listing copy.
---

# appbook

The CLI is `appbook` (installed with the README quickstart installer, or from source with `cargo install --git https://github.com/kirmalyshev/appbook`; this skill is linked by `appbook skill`).
`appbook <yaml>` alone runs the whole flow below in the terminal; `appbook <url|idea>` is the non-interactive quickstart. Every answer lives in ONE file,
`appbook.yaml`, in the person's own project.
**Run from inside that project** (the CLI takes the git toplevel of the cwd, or `--project <dir>`); the checkpoint is
`<project>/product/appbook/appbook.yaml`. The first run asks where it lives, recommending that default (`--dir <path>`,
relative to the project, overrides); later runs find it again with no arguments. Everything about the product lives
under that folder, never in the appbook repo or a global file; the CLI refuses to write inside appbook itself (exit 2).
```
product/appbook/  appbook.yaml · store/<competitor>/<cc>/ (fetched, one folder per country) · screens/<competitor>/<topic>/ (own captures)
                  creatives/<competitor>/ · boards/ · book/ (generated; book/ and store/ are gitignored)
```
An explicit `<yaml>` path still works in every command below, and then everything sits next to that file.

## Fast path

For the agent-agnostic setup that asks at most three questions, follow the canonical [ONBOARDING.md](https://github.com/kirmalyshev/appbook/blob/main/ONBOARDING.md). Do not copy or restate its steps here; this skill is the deeper grill for direction, boards and app parts.

## 1. Grill, only what is missing

Run the interview as a **grill**. If the `/grill-me` (`grilling`) skill is installed, follow it. If not, follow this:
the questions are a **design tree**; work it in **rounds**. The **frontier** is every question whose prerequisites are
settled. Each round, ask the whole frontier at once: number the questions (`❓ **Q1** - **title**: body`), give each a
`➡️` recommended answer, wait for the answers, recompute the frontier, repeat. Facts are your job: look them up
before asking (below), put only decisions to the person. Done when the frontier is empty and the person confirms.

**The checkpoint is `appbook.yaml`.** Save every answer after each round. To start or resume, run
`appbook missing <yaml>` (unanswered keys, one a line, exit 0 when none): the frontier is those keys, minus any whose
prerequisite is still open. Detection is already applied there: parts the product kind excludes (for example Mobile
and Store for a web-only product) are not in the frontier. A resumed session asks only what is left. The CLI
`appbook interview <yaml>` asks the same questions one at a time; it is the fallback (`-` answers "none", blank skips). Its optional store-card question accepts `none` for no pictures at hand (recorded as empty lists) or entries like `header=cards/me.png; Rival search=cards/rival.png` (`Rival search=none` or `Rival search=-` writes that one file as `null`) and writes minimal `app.store.cards` / `competitors[].store_cards` entries.

The tree, each node with what to look up first and the recommended answer:

1. **App and market** (`app.*`, `market.*`, `direction.*`). Recommend from the repo (README, product docs) before asking.
   Countries and category gate the store lookups below, so ask them first. `market.locales` (right after countries) is the
   languages the app ships, first is the default; `-` means one language. A board file `<name>-<locale>.html` is that locale's
   variant; without a suffix, the nearest folder inside the project naming a declared locale decides (`boards/de/paywall.html`),
   and an unmarked board is the default's. Both books get a Country / Locale filter only when there are two or more.
2. **Competitor list** (`discovery`, `competitors`). Fill `app.keywords` (two to five App Store keyword phrases), then run
   `appbook discover <yaml>`: it searches every keyword in each `market.countries` across the iOS and Mac App Stores,
   reads the category top charts per country, and ranks recurring candidates without writing them to yaml. Add names
   the person already has and use web search for site-only apps. Recommend the 3–5 apps that recur. `discovery` records how the list was found.
3. **WHERE branches, per competitor** (`competitors.<i>.sources.<kind>`; ask all competitors' branches in one round):
   - `store`: Apple lookup per country in `market.countries` (`appbook fetch` does it); recommend the store page URLs.
   - `screens`: store screenshots (fetched), the person's own captures, onboarding and paywall recordings: where
     they live and who records them. Captured folders also go under `captures:` named like the app's sections.
   - `creatives`: Meta Ad Library, TikTok Creative Center, Apple Ads, Google Ads Transparency Center, YouTube. Per
     competitor, recommend the query or URL for each (e.g. the Ad Library search URL with the app's name). Ask the
     person to screenshot the ads worth keeping into `creatives/<competitor>/` (file names free); `design.html#part=compare` shows
     them as a strip, and always adds a Meta Ad Library search per country by the app's name.
   - `reviews`: `appbook fetch` already reads the latest App Store reviews per country; ask only what to look for in
     them (complaints, praised features).
   - `pricing`: the store IAP list, paywall captures, web checkout.
   Record WHERE only; do not scrape ad libraries, and do not copy reviews by hand (fetch reads them). A branch known to be empty is `[]` and counts as answered.
   An old flat `sources: [..]` list still loads and counts as answering every branch.
4. **Per competitor facts** (`url`, `prices`, `claims`, `captures`, optional `store_cards`): `appbook fetch <yaml>` first, then recommend the store
   claims and prices it found; ask only what the person has seen elsewhere. `url` is the competitor's public pages
   (homepage, pricing, `;` separates them); recommend them from their site or store page. `appbook thumbs` captures them
   full-page at phone and desktop width into Reference; `-` means none. When the person has saved App Store header or
   search-card pictures on disk (appbook does not fetch them), record them under `competitors[].store_cards` and
   `app.store.cards` — each entry has `kind` (`header`, `search`, or `phone` for a real-phone product-page capture shown
   in Header), `file` (relative to `appbook.yaml`; absent/`null` means "looked, there is none" and renders `none`, whereas
   an app with no entry renders `not collected`), `medium` (short free text like `picture`, `still of a video`, `first
   screenshots`), and optional `date`, `source` (http(s) URLs become links), `country` (panel prefers that country, else
   country-less, else others with their country in the caption), and `note`. When any store cards exist, the Compare side
   panel shows a **Frames / Header / Search card** switch (`view=` in the URL hash).
5. **Visual direction and parts** (`direction.*`, `parts.*`): references, mood, colours as hex, typeface, what to
   avoid; then the design-book parts detection selected. Appbook detects the kind from the own App Store lookup and
   landing HTML (store links, Mac/Windows downloads, sign-in/`app.` web signals), prints it as `kind: ...; parts: ...`,
   and never writes the detection back to yaml. An explicit `parts.<x>` object or `false` is the override. Ask each
   selected `parts.<part>` only when its files are not already answered:
   - `landing`: a glob of landing captures (`landing/*.jpg`), `site=<built-site-folder>` alone or with one or more landing URLs, separated by `;` (`site=dist; https://example.com`); each URL is captured full-page at phone and desktop width. In yaml, `site` names the folder and optional `pages` globs select its html pages for the same captures; the Landing part titles them from their html and marks public URLs **Live**. Assets may be committed image files.
   - `mobile`: sections as `Section=glob; Section=glob`; optional `steps` in yaml for an ordered, numbered flow (`title`, optional `note`, `boards`) and optional `flows` for multi-board rows (`section`, `heading`, `title`, `boards`). Boards may sit in one folder per language (`boards/en/paywall.html`, `boards/de/paywall.html`); a `-de` suffix still works and wins when both are present. Give each board you draw a `<title>` and a one-line `<meta name="description">`: the book shows them as the screen's name and note.
   - `web`: `map=web-map.json` for Now → Target rows (`{now,target,screen,state,width,note}`), plus the sections' screen names; ordered onboarding `steps` may be repeated here.
   - `desktop`: sections as `Section=glob; Section=glob`, the same shape as `mobile` (`steps`, `flows`), rendered wide for Mac and Windows screens; the glob/list may also name local jpg/png/webp images or http(s) image URLs, downloaded once into the book output.
   - `store`: a frame glob or list with `{locale}` (`store-frames/{locale}/*.jpg`), optional `large` phone frames and `play` assets in the same shape, `dirs` when folder names differ from locale codes, `unlisted` locales when frames exist before the store listing does. Patterns without `{locale}` are shared by every language.
   - `reference`: `yes` when `competitors[].captures` has `landing`, `store`, `onboarding` or `product` folders or `competitors[].url` has public pages to capture; the reserved `captures.beside` mapping (board path or stem → capture) places a competitor capture beside the board it informed; a capture inside that competitor's Reference folders also links both ways (Informed by / Used in), while one outside them simply stays beside the board.
   - `icons`: optional, never a required question — when the person mentions app or tab icons, one `sizes` list (default 16/24/32/60/120 CSS px) and `sets` of title/files (glob or list: svg, png, jpg, webp, ico) with optional per-set `sizes` and `note`; the book shows every file at each size on a light and a dark ground and marks a raster smaller than its shown size.
   - `system`: optional, never a required question — when the person names design-system colours or type styles, `colours` entries of name/light/optional dark/optional note (the book shows swatches and the WCAG contrast of text-on-background) and `type` entries of name/family/size/weight/line/sample; `system: {}` alone shows the `direction` answers; `tokens` may point at one project css file so colours are not typed twice.
   `-` skips a part. Legacy `screens:` still becomes the Mobile part when `parts.mobile` is absent.

Never invent a price, a claim or an id. Known to be unknown is an empty value (`prices: []`, `app_store_id: ""`): it
counts as answered. Absent means not asked yet. Saving rewrites the whole file, so comments in appbook.yaml do not
survive. Schema: `src/spec.rs` `Spec`; the demo `examples/mealmark/product/appbook/appbook.yaml` is a full example.

## 2. Fetch, then build

`appbook fetch <yaml>` pulls every competitor's App Store listing (icon, screenshots, price, rating, description) and its latest reviews (`reviews.json`, up to 50)
from Apple's public lookup API into `store/<slug>/<cc>/` next to appbook.yaml, one folder per country in `market.countries`
(a confirmed id with no listing in one country is cached and printed as `not sold in <CC>`, shown in `design.html#part=compare` for that country, and is not a failure; the table row reads the first country). An old
`store/<slug>/meta.json` is not read: run `appbook fetch --refresh` once. A competitor whose id is absent is searched by name; the printed proposal
(name, title, seller, id, store URL) and candidates are used for that run only, and fetch never writes them to appbook.yaml. Read the proposal to the
person and ask `Is this <title> by <seller>? (y / id / -)`: `y` writes the proposed id, an id or store URL writes that id, `-` writes `app_store_id: ""`,
and blank leaves it unanswered. Until one is written, `appbook missing` keeps naming `competitors.<i>.app_store_id`. `app_store_id: ""` means not on the App Store:
no search, no failure, and `design.html#part=compare` says so once per section rather than per country. `--refresh` fetches again.

`appbook build <yaml>` writes `book/design.html` (with the Compare part and side panel at `design.html#part=compare`) and a short `book/compare.html` redirect next to appbook.yaml (the folder's own .gitignore
already lists book/ and store/). Internal links may name a section id or tile key; they open the right part/sections, clear only the filter hiding the target, mark it briefly, and keep the target in `#to=` so Back and copied links work. Then `appbook thumbs <yaml>` captures every board the design book shows that is
missing or older than its board or linked CSS, plus every landing URL, built landing `site` page and competitor `url`, in one Chromium (it installs Chromium itself on first run). The book marks those generated board pictures **Older than its board** and built-site pictures **Older than its page**, both with file times; a person's own `shots` get a two-minute checkout grace, and a Now picture of the live product is not a board picture. Run it again
after a board changes, it renders only what moved. A competitor page that blocks or fails is logged with the competitor
and URL and skipped without failing the run. Open `design.html` (and `design.html#part=compare`), take screenshots, and show the person; say what is still missing
from `appbook missing` rather than calling the book done.
