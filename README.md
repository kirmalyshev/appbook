# appbook

You answer questions about your App Store app: your competitors, your market, the look you want. appbook turns
the answers into two web pages you can open in a browser.

## If you are an AI agent

Read [`ONBOARDING.md`](ONBOARDING.md) and follow it. Do not start before you have read it.

## If you are a person

Give your agent (Claude Code, Claude Desktop, Codex, Cursor, Gemini CLI) this repository's link and say what you want. For example:

> Make an appbook for my app: https://github.com/kirmalyshev/appbook

> https://github.com/kirmalyshev/appbook — make an appbook for my site https://example.com

> https://github.com/kirmalyshev/appbook — make an appbook for my idea: a habit tracker for runners

Or, in your agent, run:

```text
Read https://raw.githubusercontent.com/kirmalyshev/appbook/main/ONBOARDING.md and make an appbook for this project.
```

The agent installs appbook, asks you three questions, and builds both books.

## What you get

- **design-book** (`book/design.html`): one page with the app parts behind one switch — Landing, Mobile app, Web application, Desktop app, App Store & Play, Compare, Reference, and optional Icons and Design system parts — with locale, design-type and part filters kept in the URL hash, collapsible sections, and a resizable Compare side panel for comparing several store sets (and optional App Store headers and search cards) side by side beside competitors.
- **compare redirect** (`book/compare.html`): a short page that redirects to `book/design.html#part=compare` (or `book/design.html` when there are no competitors) and keeps `#cmp=` (and `#view=` when store cards exist) from old links.

Links inside `design.html` may name a section id or a tile's logical key. Following one opens its part and collapsed sections, clears only Locale or Design type when one hides the target, marks the target briefly (without motion under reduced motion), and writes the target as `to=` in the hash, so Back returns and a copied link opens the same place. Bare `#section` links from older books still work.

A plain click or Enter on a picture opens it large in a dialog on the same page, with Previous/Next inside its row, a full-size toggle, and its path in `view=` for a copied link. Ctrl/Cmd/Shift and middle clicks still open the file directly; Esc, Close, or Back returns to the page exactly where it was.

## Install details

The no-agent install is one shell command:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/kirmalyshev/appbook/releases/latest/download/appbook-installer.sh | sh
```

It installs a prebuilt binary; no Rust and no API keys. Prebuilt archives, checksums and the shell installer are attached to each GitHub release for Apple Silicon macOS, Intel macOS and x86_64 Linux.

From source instead:

```sh
cargo install --git https://github.com/kirmalyshev/appbook
```

You need [Rust](https://www.rust-lang.org/tools/install) for a source install. From a source checkout, `cargo install --path .` is the same install. Nothing else to set up: appbook downloads the pinned Chrome for Testing build the first time it uses one. On Linux, if Chromium cannot start because shared libraries are absent, appbook names the missing libraries and the `apt-get install` line that provides them. Linux arm64 has no Chrome for Testing build; install `chromium` or `google-chrome` there, or set `APPBOOK_CHROME` to a Chromium binary.

### Keys

None. The basic run uses Apple's public lookup API and public web pages, so nothing needs an API key today.

## Use

Run it from inside your app's project (any subdirectory of its git repo):

```sh
cd path/to/your-app && appbook
```

For the non-interactive one-command run, pass a URL or an idea instead:

```sh
appbook https://your-site.com        # or: appbook "a habit tracker for runners"
```

This creates `product/appbook/` in the current project, builds both books without an interview, and opens `design.html` when a graphical display is available. A URL becomes the app's Landing capture; quoted text that is neither a URL nor a file is treated as the idea's name and pitch. A first URL run writes only the minimal answers (`app.name` from the page title or domain, the landing URL, market `US`, locale `en`); an existing `appbook.yaml` keeps its answers and gains that URL once. An idea run writes the text as `app.name` and `app.pitch`. Both then fetch, capture, build, print both paths, and open the design book when possible. Plain `appbook` remains the incremental interview:

Everything about the app lives in that project, in `product/appbook/`; the first run asks for the folder and
recommends that one (`--dir <path>`, relative to the project, picks another; `--project <dir>` another project).
The next `appbook`, from anywhere in the project, finds the folder again. appbook refuses to write inside its own repo.

```
product/appbook/
├── appbook.yaml      your answers; the checkpoint
├── store/            App Store listings and reviews per country: store/<app>/<cc>/  (gitignored)
├── screens/          your captures: <competitor>/<topic>/
├── creatives/        ads you saved (screenshots): <competitor>/
├── boards/           your screen designs (HTML)
├── landing/          existing landing captures, when you have them
├── web-shots/        existing web app captures, when you have them
├── store-frames/     store frame images per locale, when you have them
├── ref/              competitor reference captures: <competitor>/<landing|store|onboarding|product>/
└── book/             the two pages, generated         (gitignored)
```

It asks only the questions your file does not answer yet, saves after every answer, downloads the competitors'
App Store listings, captures their public pages (`competitors[].url`) for Reference, takes pictures of your screen
designs, builds both pages and prints where they are. A competitor
with `app_store_id: ""` is answered as not on the App Store: no search, and one line saying so in the Compare part of `design.html`.
A confirmed id missing from one market country's store is likewise a fact, not a failure: fetch prints `not sold in <CC>`, caches it, and `design.html#part=compare` shows it for that country.
A competitor with no id is searched by name; fetch prints the proposed match, its store URL and the other candidates, uses the
match only for that run's gitignored store cache, and never writes it into `appbook.yaml`. Write the id there only after the person confirms it.
Optional `app.keywords` are App Store search phrases used by `appbook discover`; when absent, discovery derives up to five phrases from the app's name and pitch. Discovery prints at most ten cache-only candidates and writes nothing. When fewer than three competitors have store or landing capture data, the build and `design.html#part=compare` warn to run discovery.
To compare App Store product-page headers and search cards beside the screenshot frames in the Compare side panel, add `app.store.cards` (your own app) and `competitors[].store_cards` in `appbook.yaml`. `appbook interview` ends with one optional question for them: answer `none` when you have no such pictures at hand (recorded as empty lists), blank to skip, or entries such as `header=cards/me.png; Rival search=cards/rival.png` (`phone` is also a kind); it writes minimal card entries and date, source, country and note can follow in yaml. In one entry, `=none` or `=-` records `file: null` for that owner and kind. Each entry takes `kind` (`header`, `search`, or `phone` for a real-phone product-page capture shown in Header), `file` (relative to `appbook.yaml`, or omitted/`null` for the stronger claim "looked, there is none"), `medium` (short free text such as `picture`, `still of a video`, or `first screenshots`), and optional `date`, `source` (an `http(s)` URL becomes a link), `country`, and `note`. appbook does not fetch these pictures; when any valid entry exists, the panel shows a **Frames / Header / Search card** switch (kept in `#view=`).
Run it again any time: it redoes only what changed. `appbook path/to/appbook.yaml` still works with an explicit file.

## Try the demo

```sh
git clone https://github.com/kirmalyshev/appbook.git && appbook appbook/examples/mealmark/product/appbook/appbook.yaml
```

It builds both pages for a sample calorie-tracking app into `appbook/examples/mealmark/product/appbook/book/`.

## The design book's parts

`parts:` in `appbook.yaml` says which parts exist and where their files are. A part set to `false` (or answered `-` in the interview) is skipped; its radio and pane do not render.

When a part is absent, appbook detects the product kind (`ios`, `android`, `mac`, `desktop`, `web`, or `idea`) from the cached App Store lookup for `app.app_store_id` and the landing HTML cached beside the landing captures. App Store/Play links select mobile, Mac App Store and Mac/Windows download links select mac/desktop, a page with both mobile and desktop store links selects both parts, sign-in or an `app.` subdomain with no downloads selects web, and no store id or landing URL is an idea. When those signals are absent, an already answered mobile, desktop, or web part is the weaker fallback evidence. Detection fills only absent parts; an explicit part object or `false` always wins, and nothing is written back to `appbook.yaml`. A full run prints one line such as `kind: mac (Download for Mac link on forthtap.com); parts: desktop, landing, reference`. A selected part with no content yet renders one note naming the `parts.<x>` field to fill, rather than a missing-board pane.

```yaml
parts:
  brand:
    icons:
      - file: assets/icon.svg
        label: Light       # optional; the file name is the fallback label
    note: The plate is the brand. # optional line beside the icons; `app.pitch` is the intro above them
  links:
    Direction: direction.html
  landing:
    url:                         # full-page captures at 390/1280; one URL or a list
      - https://example.com
      - https://example.com/help.html
    site: dist                   # optional built-site folder, relative to appbook.yaml
    pages: [index.html, pricing/index.html]  # optional globs; default every .html in site
    assets: [assets/icon.svg, assets/favicon.png]
  mobile:
    shots: renders/boards/**/*.jpg   # optional existing board renders; appbook thumbs renders the rest
    now: live/*.jpg                    # optional live captures; <locale>-<board>.jpg names a locale capture
    sections:
      - section: Onboarding
        boards: boards/onboarding-*.html
        steps:             # optional flow order; rows are numbered 1 · …
          - title: Welcome
            boards: boards/onboarding-1-welcome.html
          - title: Goal
            note: One question, one tap.   # optional line under the title
            boards: boards/onboarding-2-goal.html
      - section: Paywall
        boards: [boards/paywall*.html]
    flows:                       # optional multi-board rows; section places one under its h2
      - title: Welcome → paywall
        section: Paywall
        heading: Onboarding → the paywall
        boards: [boards/onboarding-1-welcome.html, boards/paywall.html]
  web:
    map: web-map.json            # rows of {now,target,screen,state,width,note}
    base: .                      # what target paths in the map are relative to
    now: web-shots/*.jpg
    sections:
      - section: Home
        screens: [home]
  desktop:                       # same shape as mobile, rendered wide; boards may also be images
    sections:
      - section: Editor
        boards: [boards/desktop-*.html, desktop-shots/*.jpg, https://example.com/editor.jpg]
  store:
    frames: store-frames/{locale}/*.jpg
    large: store-large/{locale}/*.jpg  # optional large phone frames
    dirs: {en: en-US, de: de-DE} # locale code → folder name, when they differ
    unlisted: []                 # locales designed but not live in a store yet
    play: store-play/{locale}/*  # a glob or a list; no {locale} means shared
  reference: {}                  # competitors' capture folders + competitors[].url public pages
  icons:                       # optional Icons part: each file at every size on light and dark ground
    sizes: [16, 24, 32, 60, 120]   # optional CSS px; this is the default
    sets:
      - title: App icon
        files: [assets/icon.svg, assets/icon-dark.svg]   # glob or list: svg, png, jpg, webp, ico
        sizes: [29, 60, 120]     # optional, wins over the part's sizes
        note: The plate is the brand.
      - title: Tab bar
        files: assets/tabs/*.svg
  system:                      # optional Design system part: swatches, contrast, type styles
    colours:
      - {name: Background, light: "#F7F6F2", dark: "#17191C", note: Behind everything}
      - {name: Accent, light: "#1E6B3C"}
    type:
      - {name: Title, family: Montserrat, size: 28, weight: 700, line: 1.2, sample: "Snap a plate"}
    tokens: boards/board.css      # optional: read colours from this css file's custom properties
```

For landing captures you already have, use `shots: landing/*.jpg` instead of `url`. For a built local site, use `site`: `appbook thumbs` serves that folder on loopback for the run and captures the matched pages full-page into `book/shots/site/`; a page is rendered again when its html file or any non-html site file is newer, and the book output, `node_modules` and dot-folders never count as site files. The Landing part shows each page at phone and desktop width with its html title, the shared language rule, and **Older than its page** when its input moved; a public `url` row beside it is marked **Live**. A board capture you already have is named like its board, `<board>-390` or `<board>-1280` as jpg, png or webp; where several folders hold that name, the book takes the one whose path inside the project holds the board's own folders, the nearest counting most. It never takes one from another language's folder (`de/` is also the folder of `de-DE`) or one that fits another board of that name as well or better, and it shows none when it cannot tell. When that picture is older than its board or the board's linked CSS, the caption carries a small **Older than its board** mark with both file times in its title. Generated captures under `book/shots/` are strict, so `appbook thumbs` and the book agree; a person's own `shots` use a two-minute grace because a fresh checkout writes every file together. The build prints one count line when there are such pictures, and a Now capture of the live product is not marked as a board picture. The Mobile and Web parts share section names where the product does. A board's language is its `-<locale>` name suffix when it has one, else the nearest folder inside the project naming a declared `market.locales` entry (`de` and `de-DE` name one another, exact first), else the default. Thus `boards/en/paywall.html` and `boards/de/paywall.html` are one row and one logical screen; suffixes and language folders may be mixed, and undeclared folders stay ordinary folders. Under one locale the book prefers its variant and marks the default when it falls back. Steps, flows, web-map targets and captures use the same language rule, so a board never wears another language's capture. A row is named by its board: the page's `<title>` (without the app's name) and, as a line under it, its `<meta name="description">`; a board without a title, or with one that other boards of the section share, is named by its file. A section's optional `steps` list orders its rows in flow order and numbers them (`1 · Welcome`), and a step's own `title` and `note` win; a step may point at boards outside the section's own glob. Desktop sections accept local jpg/png/webp images beside HTML boards; an http(s) image URL is downloaded once by `appbook thumbs` into `book/shots/desktop/<section>/<file name>`, and a failed download is logged without failing the run. The Web part renders every map row as Now → Target, and a configured section with no web tile says so instead of rendering an empty gap. Store sections show one language at a time: phone frames, optional large phone frames and Play assets sit together in each language block, and All lists the blocks one after another. Each of `frames`, `large` and `play` is a glob or a list; `{locale}` expands through `dirs`, while files from a pattern without `{locale}` belong to every language and are not duplicated under All. A configured kind with no file in any language says so in each block; when only some languages have it, a missing language says so. Locales are named in themselves in filter chips, jump nav and headings (`English (US)`, `English (UK)` when regions disambiguate); `unlisted` adds “no store listing yet” without hiding the designed frames. Reference groups `competitors[].captures` by competitor, then Landing, App Store and Application. `competitors[].url` is one public page or a list (homepage, pricing); `appbook thumbs` captures each full-page at 390/1280 into `book/shots/reference/<competitor>/` and the Reference part shows them under Landing by page name. A failed public page is logged and skipped, never fatal. The reserved `captures.beside` object pairs a competitor capture with the board it informed (`boards/paywall: ref/nutrifaux/paywall.jpg`) and renders it beside that board. When that capture is also in one of the competitor's Reference folders and the Reference part is on, the board gains an **Informed by** jump link and the Reference picture gains **Used in** links back; language and width variants of one screen collapse to one return link, and a capture outside those folders never gets a dead link. Every h2/h3/h4 section is collapsible in the generated page. The Icons part shows one row per file: its name, then the icon at each size side by side, once on a light ground and once on a dark ground, both always shown and named in text. The CSS width and height are the real size with `object-fit: contain` — no scaling, no crop; a raster smaller than the size it is shown at is marked "Smaller than 60 px", an svg never is, and an unreadable file shows without the mark. A set whose `files` match nothing gets one line naming `parts.icons.sets`. Icons render through `<img>`, never inlined, so an svg cannot carry a script into the book; they belong to no language and no design type and stay visible under every filter. The Design system part shows each colour as light and dark swatches side by side with their values as text (a missing dark value reads "same"; only valid hex colours reach a swatch, anything else stays text), the WCAG 2 contrast ratio beside colours named text or ink when a background exists, and each type style in its own size, weight and line height with the values as text — no font is loaded from the network. `system: {}` falls back to the `direction.colours` and `direction.type` answers, unnamed. With `tokens`, colours come from the custom properties of one css file: `--name: <hex>` in `:root` or `html` is the light value, the same name in `@media (prefers-color-scheme: dark)` for `:root` or in `[data-theme=dark]`/`.dark` the dark one; a token with a hex on one side shows the other side as written, a token with a hex on no side is left out and counted in one line, and the Dark cell stays empty when no dark rule was read in the file; a `colours` entry of the same name wins over the token and may add its note, and a missing file is one line naming `parts.system.tokens`.

## One step at a time

Each of these takes the same optional `path/to/appbook.yaml` (default: the project's folder, as above):

```sh
appbook interview   # ask what is missing
appbook missing     # list what is still unanswered
appbook discover    # rank App Store competitor candidates by keyword, country, iOS/Mac and category charts
appbook fetch       # download the competitors' App Store listings and latest reviews, one folder per country (--refresh: again)
appbook thumbs      # take pictures of changed screen designs, landing URLs and competitor public pages
appbook build       # write the two pages
```

## In Claude Code

```sh
appbook skill
```

links the appbook skill into `~/.claude/skills/appbook`. Then ask Claude for "an appbook for my app" and it runs
the interview in conversation as a grill (with `/grill-me`, or its own five-line version of it): numbered rounds of
questions, each with a recommended answer, facts looked up for you, `appbook.yaml` saved after every round, so a second
session asks only what is left. For every competitor it also asks where to find their store page, screens,
ads, reviews and pricing. If something else is already at that path, `appbook skill` stops and leaves it alone.
