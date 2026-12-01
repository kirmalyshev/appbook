# forthtap: a test run on an outside product

`appbook examples/forthtap/product/appbook/appbook.yaml` builds both books for [forthtap.com](https://forthtap.com), a
macOS companion app for Lightroom Classic sold by direct download (not on the App Store). The answers come only from
public pages (forthtap.com, help.html, competitors' home pages, Apple's public search API) on 30 Nov 2026: no sign-in,
no forms, no download. forthtap.com has no robots.txt (every path serves the home page). Both `/` and `/help.html` are
landing captures.

Unknown from public pages, answered as an honest guess or empty:

- `market.countries` DE, US: a guess from euro-only prices; the site names no market.
- `market.category` Photo & Video: the Mac App Store category it would have; it is not listed.
- `direction.avoid` []: a decision, not a fact; `direction.*` reads the live site's CSS, not a brief.
- Imagen: imagen-ai.com answers with a Cloudflare challenge (403); claims and prices are empty.
- TourBox prices: product pages not read. Aftershoot prices: the home page lists four, without plan names.
- Competitors' reviews and creatives: none on the App Store; ad libraries are linked, never scraped.
- `parts.desktop` uses two public images already on forthtap.com (`assets/hero-loop-frontal-poster.jpg` and `assets/lightroom/active.jpg`); `appbook thumbs` downloads them into the gitignored book output.
- Reference captures come only from competitors' public pages; Adobe and Imagen answer the automated capture with 403, so those shots are absent and the failures are logged, never fatal.
