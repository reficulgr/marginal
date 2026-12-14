# Marginal

*The margins are the point.*

Marginalia, post-it notes, external pages and hyperlinks for your book folder.

Point Marginal at a directory of books (PDF today; EPUB/MOBI/DJVU/CBZ are
indexed and slated for later milestones) and annotate with a visual layer
that lives *around* the text:

- **Post-it notes** — analog paper cards pinned anywhere on the page by a red
  pin, hanging on the dot-grid desk. Hand-tilted silhouettes, dog-ear-free
  since v2, paper grain, feathered gaussian shadows, elastic ink height,
  resizable with a 15-characters × 7-lines floor.
- **Notes born from the words** (since v0.4) — sweep-select a passage and the
  📌/🗒 arms marry the note to it: the post-it's pin lands on the middle of
  the selection and is *not draggable* — it means something. The desk draws
  the underline beneath the exact words, the strip keeps the passage in full
  on a typewriter slip (Special Elite) with the handwriting beneath it, and
  marginalia snaps its dot to the line holding the passage's last word. The
  mapping is precise — the sweep is refined into one clipped patch per
  touched text line — and a superseded answer is refused on arrival, so a
  stale selection can never anchor a note.
- **Selection handles** (since v0.6) — the mobile phones' selection: after a
  sweep, a small red droplet hangs under the passage's first word and another
  under its last, and each one drags. Pull an end and the words, the underline
  and the quote follow the pointer — across lines, never crossing the twin.
  Hovering a saved note's words reveals the same handles: drag an end and let
  go to move the note's passage in place (the store writes on release, Esc
  reverts).
- **External pages** (since v0.5) — link a page of *another* book to any spot
  or to any selected passage. The 🔗 arm opens the picker: the searchable
  library, a page stepper clamped to the book's length, and the chosen page
  rendered live on the left (a fill ring while it renders, ↻ to try again).
  Confirming lays the *target page itself* on the desk — a photo of it at
  the page's true aspect ratio, hand-tilted by the same seeded angle the
  paper uses, a slim charcoal strip beneath naming `→ Title · p. N`, and the
  caption on a small paper chit in the same mat the strip's tile carries.
  A link's furniture is steel, not red: a link is a paperclip, not a pin.
  The pin still drags on point-linked notes; text-linked pins keep their
  passage and never move. Clicking the photo jumps — a flip when the target
  is this book, a whole reader swap when it isn't — and targets are content
  fingerprints, so links survive file moves.
- **Clones: a pointed-at page knows it** (since v0.5) — a link lives on its
  source page, and its destination now shows a *clone* of the link: the
  source page's own photo, laid at the same angle, labeled
  `← Title · p. N`. Clicking returns to the source (a round trip, across
  books too); dragging is remembered per destination book and page. Clones
  are derived, never stored twice — delete the source note and the clone
  (and its remembered spot) go with it, no ghosts.
- **Web images** (since v0.7) — paste a picture's web address and the
  picture itself lands on the desk like a page photo: steel clip, a strip
  naming `→ 🌐 example.com`, caption chit beneath, pinnable at a spot or
  born under a swept passage. Fetched off-thread and verified by its bytes
  (magic signature, a full decode, size caps) — an HTML error page can
  never pass for a picture. The bytes are remembered in the library
  database, so dead links and offline reading change nothing; ↻ on the
  note's menu refetches. Clicking the photo opens the origin in the
  browser; the notes strip carries the tile with its caption.
- **Web pages** (since v0.7) — paste a page's address and a small 16:9
  photo of its front lands the same way: rendered indirectly, from the
  card image (`og:image`) the site itself publishes — two plain downloads,
  no browser engine anywhere. Pages that publish no card wear the generic
  uniform (the desk's own charcoal, dot grid and an empty frame — painted,
  never stored), and ↻ looks again; the picture, once fetched, is cached
  by the page's address and immortal like everything else on the desk.
- **Right-click, everywhere** (since v0.7) — bare paper offers the
  create-here menu: a post-it or marginalia at the very pointer, a tab,
  and the three link pickers with the pin where you clicked, so the
  toolbar becomes optional even for placements. Held words add 🔖 Bookmark
  this page and 📋 Copy the passage to the quick-create menu; every note's
  menu gains a 🎨 five-color row (the one property nothing could change
  before) and 📋 Copy note text.
- **Hyperlinks** — connect any note to another note, any page of any book
  (by content fingerprint), or an external URL. Hand-drawn dashed threads,
  drawn across spreads when both notes are open. In the notes strip each
  connection is listed right under its note — click it to jump (across
  books too; URLs open in the browser), ✕ to remove just the link. The desk
  hover bar grows one `→` per link. These are the connections *attached to*
  a note; whole notes whose body is a destination live under External pages.
- **The notes strip** — fixed sidebar UI: 20%-transparent Midnight laid
  over the full-width desk. Pages, notes and the dot grid show through
  the translucency and pan beneath it like anywhere else. Content drag
  stays dead; the scrollbar and the wheel move the strip while the
  pointer rides it (the wheel anywhere else pans the desk). Soft drop
  shadow and a wisp of emulsion grain. Every annotation renders as it
  appears on the desk — paper tiles, chalk handwriting, link notes as
  their page photos on the mat — grouped by page, in reading order,
  connections listed directly under their note. Text-linked notes carry
  their full typewriter passage; at the very foot, **Pointed here** indexes
  every incoming link with a small photo of its source page, its quote in
  the hover, clickable back to the source.
- **Bookmark tabs** — bookmark stickers on the page's top edge: a frosted
  slip with a colored tip poking past the edge (the part a closed book
  shows), its Rock Salt title reading up the spine. A tab never takes a
  chosen spot — it hangs at its page's *address*, the page's exact
  percentage along the edge, the same station its pennant uses on the
  ruler; the far ends nudge inward just enough to stay on paper. A second
  tab on the same page hugs the first with a tiny gap. Every page that is
  not on screen contributes just its tip over the edge — the closed
  book's skyline, split at the spine in book view (previous pages over
  the left sheet, future over the right). Hovering a tip confesses its
  name vertically in white chalk; clicking it jumps to the page. In the
  notes strip the tabs lie flat, title upright, like the post-its they
  share a painter with; double-click retypes one in place. There is no
  drag: peel and re-stick.
- **The bookmark shelf** (since v0.7) — the strip pins the bookmarks in a
  fixed shelf above the scrolling film, so the wheel never takes them
  away; a chevron folds the whole shelf down to one quiet header line
  (`▾ 🔖 Bookmarks · N`) when the space is wanted. A tab's title there
  keeps its full 14pt ink and wraps onto extra lines — the slip grows
  taller, never smaller; if the tabs outnumber the room the shelf's own
  inner wheel takes over, capped near half the strip so the notes below
  never disappear.
- **Marginalia** — white chalk handwriting (Rock Salt) floating beside the
  page, its dashed thread crossing the sheet to underline the exact passage.
  The anchor dot is draggable to re-target. The margin is a solved column:
  when notes would overlap (deep zoom-out), a clashing note reflows wider
  into the free desk — fewer rows, shorter box, top still pinned at its
  dot — and whatever still collides slides down the strip, hanging from
  its dot by its thread. Single-row notes are pins: never widened, never
  moved, never overlapped — the solve stops at them. Judged on measured
  text every frame from the notes' original widths (never written back),
  so the arrangement reverts by itself as the crowding goes away.
- **Book view** — facing pages with a binding gutter: left = even, right =
  odd, title page alone on the right. ◀ ▶ flip spread by spread. Marginalia
  hangs on the outer margins; the spine stays clean. Single-view and
  book-view keep separate, independent card arrangements.
- **The ruler** — a transparent strip floating over the desk: tick marks
  every 2% of the page span, chapter skeleton in amber (from the PDF's
  embedded outline), a red hairline marker for your position, click /
  drag-to-scrub navigation, and `p.N · Chapter` hover previews. One dot
  per page, so the ruler reads as a census of where the notes live:
  pages holding a post-it in the pin's red, pages with marginalia in the
  margin dot's light blue just above it, and pages that are the
  destination of an external link in the clip's steel.
- **Pannable desk** — hold space (or middle-drag) to move everything around;
  ctrl+wheel zooms; the wheel pans. Ctrl +/=/−/0 mirror the toolbar's
  +, − and Fit for the *page* (a note being typed keeps those keys for
  itself). Each book remembers the page you left it at and resumes there.
- **Loading** — pages arrive preview-first: small quick renders land inside
  the eye's budget and upgrade in place; visible pages outrank far ones.
  A small ring fills on a placeholder page, capping short of complete so
  the desk reads "coming", never "done-while-stuck". A page that breaks
  heals itself on a patient backoff ladder (4s→8s→16s→30s), and the
  error toast carries a ↻ button for the impatient.
- **Installing** — `cargo run` is the dev loop; to keep Marginal, run
  `pkgbuild/install.sh`: it builds the release binary and installs it with
  a launcher entry and icon into `~/.local` (binary on your PATH at
  `~/.local/bin/marginal`, opens from the app launcher). A system-wide
  `makepkg` install uses the same files staged into `pkgbuild/src/`. Fonts
  are compiled in and state lives in `~/.local/share/marginal`, so the
  binary is portable.
- **Sidecars** — export any book's annotation layer to `<book>.marginal.json`
  next to the book file and re-import it elsewhere. Books are never modified;
  annotations live in an overlay.

## Run it

```sh
./scripts/fetch-pdfium.sh      # once — installs the pdfium engine
cargo run                      # opens the app
```

Then `📁 Choose folder…`, and pick a directory containing PDFs.

Headless conveniences (useful for scripting/testing without a display):

```sh
marginal --scan <dir>                       # index a folder, print results
marginal --render <pdf> <page> <out.png>    # render one page as PNG
marginal-textprobe <pdf> <page>             # text-layer probe: lines, chars, mapping
./scripts/make-test-pdf.py /tmp/x.pdf "Title" 6   # synthetic test PDF
```

## Where things live

| What | Where |
| --- | --- |
| Library database | `~/.local/share/marginal/marginal.db` (SQLite, WAL) |
| pdfium engine | `~/.local/share/marginal/pdfium/libpdfium.so` (or `$MARGINAL_PDFIUM_LIB`) |
| Sidecar files | next to each book: `<name>.marginal.json` |

Pre-rename installs migrate automatically: the first launch moves
`~/.local/share/glossa/` data into place, and the legacy pdfium path remains
a fallback.

## Architecture (src/)

- `model.rs` — annotations: `PostIt`/`Margin` anchors (normalized 0..1 page
  coordinates, per-view-mode card positions), `TextPin`/`TextMargin` (born
  from words, on a `TextSpan`), `ExtPostIt`/`ExtTextPin` (external-page
  links carrying a `LinkTarget`), link targets (a book page, a pasted web
  image, a web page, an annotation, a URL), book formats
- `webimage.rs` — fetching by address over ehttp off the UI thread:
  pictures directly, pages via their published card (`og:image`), verified
  by their bytes (magic signature, a full decode, byte and pixel caps);
  the card image's bytes live in the store's cache, keyed by the address's
  sha256
- `store.rs` — SQLite schema: books keyed by sha256 fingerprint,
  annotations (with the `ext_slots` memory for clone positions), links,
  per-book last-page memory, thumbnails, view preferences, the
  `web_images` cache (picture bytes by URL hash)
- `pdf.rs` — pdfium-render wrapper; a global pdfium engine, page rendering,
  text-line extraction and selection→span mapping, outline (chapter)
  extraction, one-shot thumbnail threads for other books' pages
- `scan.rs` — background folder scan (size+mtime fast path) + thumbnails
- `sidecar.rs` — `.marginal.json` export / newest-wins import merge
- `theme.rs` — charcoal desk, dot grid, fonts (Rock Salt note face,
  Special Elite typewriter slips)
- `app.rs`, `library.rs`, `reader.rs`, `links.rs` — the egui app itself
- `src/bin/textprobe.rs` — a text-layer probe for debugging selections
- `src/bin/marginal-mcp.rs` — `marginal-mcp`: a read-only MCP server so
  agents (OpenCode et al.) can read your books' words and your notes

## Agents: reading your library over MCP (marginal-mcp)

`install.sh` also installs `marginal-mcp`, a hand-rolled, stdio-only MCP
server (JSON-RPC on serde_json, no SDK). It opens the same library
database **read-only** and the PDFs themselves through pdfium, so it runs
alongside the app or without it, and writes nothing anywhere. Point an
MCP host at it, e.g. OpenCode:

```sh
opencode mcp add marginal --global -- marginal-mcp
```

Six tools: `list_books`, `book_notes` (bookmarks + notes + connections +
incoming pointers + their colors, in reading order), `search_notes` (bodies and quoted
passages), `page_text`, `page_range` (≤100 pages, capped), and
`search_text` (page + line + context per hit). The `book` argument takes
a fingerprint, a title fragment, or the numeric id; ambiguous titles
answer with the candidate list. Text tools need the pdfium engine the
app already installed; notes tools work without it. Output sizes are
capped and truncation is flagged, so an agent can always re-request in
smaller slices.

Tests: `cargo test` (unit tests, a headless font/layout smoke test, and a
headless egui interaction harness in `tests/postit_flow.rs`).

## Roadmap

- [x] M1 — library scan, PDF rendering, pan/zoom
- [x] M2 — post-its + marginalia (drag, edit, colors, delete)
- [x] M3 — hyperlinks (note↔note, note↔page, note↔URL) + connective drawing
- [x] M4 — sidecar export/import
- [x] M5 — book (facing-pages) view with per-mode arrangement memory
- [x] M6 — the ruler: 2% ticks, chapter skeleton, scrub navigation
- [x] M7 — notes born from the book's own words (v0.4)
- [x] M8 — external pages: link notes, page photos, clones with memory, pointed-here (v0.5)
- [x] M9 — selection handles: mobile-style droplet ends on fresh and stored spans (v0.6)
- [x] M10 — web images: pasted picture links as page photos, cached in the library (v0.7)
- [x] M11 — web pages: their published card (og:image) at 16:9, the generic uniform when none exists (v0.7)
- [x] M12 — right-click everywhere + the pinned, chevron-foldable bookmark shelf with full-height wrapped titles (v0.7)
- [ ] EPUB/MOBI renderers
- [ ] cross-library graph view
- [ ] exported "stamped" PDF copy
