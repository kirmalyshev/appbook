# AGENTS.md — src/

| File | What |
|---|---|
| `main.rs` | `appbook [appbook.yaml | <url> | <idea>]` or `appbook <command> [appbook.yaml]`: dispatch only; no path → `locate` (flags `--project`, `--dir`); quick URL/idea input locates without asking |
| `project.rs` | `locate`: project (--project, else git toplevel, else cwd) → data folder `product/appbook/`, first-run layout + `.gitignore`, refuses to resolve inside the appbook repo |
| `run.rs` | `appbook` with no command: interview what is missing → fetch → thumbs → build, prints both pages; quick mode is the same pipeline without the interview |
| `skill.rs` | `appbook skill`: links `skill/` into `~/.claude/skills/appbook`, refuses to overwrite anything else |
| `spec.rs` | the appbook.yaml types, the questions, `missing`, load/save |
| `detect.rs` | HTTP reads (`get_many` batches independent reads in parallel) plus product-kind detection: cached own-store lookup + cached landing HTML (answered parts only as fallback evidence) → ios/android/mac/desktop/web/idea and the parts to build; mobile and desktop landing signals are additive when a page links both platforms; `prime_detection` fetches each signal once, `detect` is pure over the caches; explicit part objects/false override the pick |
| `interview.rs` | the terminal interview: asks `missing`, saves after every answer |
| `discover.rs` | `appbook discover`: optional `app.keywords` or derived name/pitch phrases × market countries × iOS/Mac App Store search plus genre-filtered category charts; ranks de-duplicated candidates by keyword/country hits then rating count, prints cache-only top 10, never writes yaml |
| `store.rs` | `appbook fetch`: Apple's public lookup API → `store/<slug>/<cc>/` one folder per `market.countries` entry; an absent id is searched by name and the hit printed as a proposal used for that run only, never written to appbook.yaml; `app_store_id: ""` means not on the App Store and is never requested; `meta.json` is written last and marks that country done; `reviews.json` (Apple's customer-reviews feed, newest 50) is cached by existing, an empty feed is `[]`, an HTTP error is a `failed` line; neither touches the listing |
| `books.rs` | `compare.html` (At a glance, In the store App Store mock phones with set switcher, Store screenshots, Reviews, Creatives, desktop/mobile landing rows, Sources) and the six-part `design.html` (Landing, Mobile, Web Now → Target, Desktop, Store, Reference); the design page carries Locale / Design type / App part radios in the URL hash |
| `quick.rs` | quickstart input classification, minimal yaml seeding for URL/idea mode, title extraction, and opening `design.html` with the platform opener when a display exists |
| `thumbs.rs` | `appbook thumbs`: one Chromium over CDP (`APPBOOK_CHROME`, then pinned Chrome for Testing, downloaded on first run on supported desktops; linux-arm64 uses system Chromium on PATH), renders board captures older than their board or its linked css, full-page captures for every landing URL and competitor `url` at phone and desktop width, and one download of each desktop-part http(s) image into `book/shots/desktop/<section>/`; phone captures drop to 1x and clip at Chromium's 16384-device-pixel height cap; competitor URL and desktop image failures are logged, not fatal; Linux Chrome start failures are diagnosed with `ldd` into missing library names plus one apt-get install line |
| `../tests/` | `cargo test`: the ported contract suite; `thumbs_port.rs` and `book_structure.rs` exercise real Chromium |

- `sources` per competitor is grouped by `SOURCE_KINDS` (one `sources.<kind>` question each); a flat list still loads and answers all kinds.
- A new question is one entry in `QUESTIONS` or `COMPETITOR_QUESTIONS` plus a field on `Spec`; `missing`, the
  interview and the skill's `appbook missing` call pick it up.
- Reviews are shown raw (lowest-rated below five stars, and five-star), never summarised; Creatives show `creatives/<slug>/` images, the http(s) `sources.creatives` and one Meta Ad Library search per country. A new library link needs a search URL verified to open without login.
- Every value that reaches HTML goes through `e()`; a test fails on a raw `<` from a competitor name.
- Under a locale a board shows that locale's variant (`paywall-de.html`), else the default locale's board of the same name; the default is `data-over` the locales that replace it. All shows every board.
- A board is shown as its capture `book/shots/<path>-<w>.jpg`, never an iframe; a missing capture shows the name. `parts.mobile`, `parts.web`, `parts.desktop` sections, their flows and web-map targets are all part of the thumbs inventory; a part may point `shots` at an existing render tree instead.
- A part detection selects but yaml leaves absent renders as a pane with one note (`Detected as …`, the `parts.<x>` field to fill), not as missing-board content; an explicitly present but empty object still renders nothing, and `false` excludes the part everywhere.
