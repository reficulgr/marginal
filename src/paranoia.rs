//! The Paranoia wall: the reader's one-view "situation room".
//!
//! Every annotated spread of the open book is an exhibit pinned on a single
//! dark board: the spread as a tilted photo under a red pin, **its notes as
//! the real thing** — post-its as pastel paper cards hanging beneath, their
//! ink wobbling like on the desk, marginalia as chalk written straight on
//! the wall — and the book's link notes as hand-drawn threads running pin
//! to pin. Links to worlds outside this book wear a badge instead of a
//! string — evidence leaving the room — and pointers arriving from other
//! books are badges on the receiving photo.
//!
//! Zoom: ctrl+wheel (and ctrl +/−/0) scales the wall in place; the wheel
//! scrolls, space+drag and middle-drag pan, exactly like the desk. The grid
//! law below fixes the wall's *shape* — zoom only changes its size.
//!
//! Layout law (agreed): the board's column:row count always aims at 16:9.
//! At 144+ exhibits the ladder is exact — k·16 columns by k·9 rows, the
//! smallest k that holds N. Below that the shape scales down tight, and
//! every imprecision bends downward: fewer columns, more rows, raggedness
//! in the bottom edge — never a partial column leaking rightward. Fill is
//! reading order, left to right, top to bottom. Notes stay within their
//! tile's strip: the row pitch never moves.

use egui::emath::Rot2;
use egui::epaint::Vertex;
use egui::{
    pos2, vec2, Align2, Color32, FontFamily, FontId, Id, Mesh, Pos2, Rect, Sense, Ui, Vec2,
};

use crate::model::{Anchor, Annotation, LinkTarget};
use crate::reader::Reader;
use crate::store::with_store;

/// Post-it ink, as the desk writes it.
const POSTIT_INK: Color32 = Color32::from_rgb(40, 40, 40);

// ---------------------------------------------------------------------------
// The layout law
// ---------------------------------------------------------------------------

/// The wall grid for `n` exhibits: (columns, rows).
///
/// 144+ exhibits sit on the exact ladder (16×9, 32×18, 48×27, … the smallest
/// k·16 × k·9 that holds n). Below 144 the 16:9 shape scales down tight:
/// columns = round half down of √(n·16/9), rows = just enough for the rest.
/// Rounding imprecision prefers rows: a borderline column count rounds DOWN
/// and the surplus takes the extra row instead — the raggedness always lives
/// in the bottom edge, never as a partial column on the right.
///
/// Fill is always reading order: row-major, left to right, top to bottom.
pub fn wall_grid(n: usize) -> (usize, usize) {
    if n >= 144 {
        let mut k = 1usize;
        while k * k * 144 < n {
            k += 1;
        }
        (k * 16, k * 9)
    } else {
        let ideal = ((n as f32) * 16.0 / 9.0).sqrt();
        let down = ideal.floor();
        // half and below bends toward fewer columns (more rows)
        let c = if ideal - down <= 0.5 { down } else { down + 1.0 };
        let c = (c as usize).max(1);
        (c, (n + c - 1) / c)
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// One exhibit: the spread's pages plus the annotations living on it.
struct Exhibit {
    pages: Vec<u32>,
    anns: Vec<Annotation>,
}

impl Exhibit {
    fn anchor_page(&self) -> u32 {
        self.pages[0]
    }
}

/// Where a routed thread hangs.
enum Route {
    /// a pin on this wall: the exhibit holding the target
    Pin { cell: usize, note: Option<usize> },
    /// a badge on the source photo instead: the pointer leaves the room
    Badge { label: String },
}

/// Route one pointer: a pin when the target hangs on this wall, a badge
/// when the pointer leaves the room. Same (source, target) seen twice
/// routes once.
fn route_target(
    src: &str,
    target: &LinkTarget,
    book_fp: &str,
    store: &crate::store::SharedStore,
    page_cell: &std::collections::HashMap<u32, usize>,
    note_cell: &std::collections::HashMap<String, (usize, usize)>,
    seen: &mut std::collections::HashSet<(String, String)>,
) -> Option<Route> {
    let (key, route) = match target {
        LinkTarget::Annotation(id) => {
            let key = format!("t:ann:{id}");
            (
                key,
                match note_cell.get(id) {
                    Some(&(cell, note)) => Route::Pin {
                        cell,
                        note: Some(note),
                    },
                    None => Route::Badge {
                        label: "→ a note".into(),
                    },
                },
            )
        }
        LinkTarget::Page { book, page } => {
            let key = format!("t:page:{book}:{page}");
            if book == book_fp {
                (
                    key,
                    match page_cell.get(page) {
                        Some(&cell) => Route::Pin { cell, note: None },
                        None => Route::Badge {
                            label: format!("→ p.{page} (here, unannotated)"),
                        },
                    },
                )
            } else {
                let title = with_store(store, |s| {
                    s.book_by_fingerprint(book)
                        .map(|o| o.map(|b| b.title).unwrap_or_default())
                })
                .ok()
                .unwrap_or_default();
                let label = if title.is_empty() {
                    format!("→ p.{page}")
                } else {
                    let short: String = title.chars().take(18).collect();
                    format!("→ {short}…")
                };
                (key, Route::Badge { label })
            }
        }
        other => {
            let key = format!("t:out:{}", crate::links::describe(other));
            (
                key,
                Route::Badge {
                    label: crate::links::describe(other),
                },
            )
        }
    };
    if !seen.insert((src.to_string(), key)) {
        return None; // the same pointer, already routed
    }
    Some(route)
}

struct Thread {
    from: usize,
    from_note: Option<usize>,
    to: Target,
    seed: u64,
}

enum Target {
    Pin { cell: usize, note: Option<usize> },
}

/// A sticky badge on a photo: a dangling thread end (a pointer to somewhere
/// outside this book) or an incoming pointer from another book.
#[derive(Clone)]
struct Badge {
    cell: usize,
    label: String,
    /// jump wish: (book fingerprint, page)
    jump: Option<(String, u32)>,
    /// true for threads arriving from other books (steel edge), false for
    /// pointers leaving this one (rust edge)
    incoming: bool,
}

pub struct Paranoia {
    exhibits: Vec<Exhibit>,
    threads: Vec<Thread>,
    badges: Vec<Badge>,
    book_title: String,
    book_fp: String,
    id_salt: u64,
    /// the wall's scale, 1.0 = fitted; ctrl+wheel turns it
    zoom: f32,
    /// pan offset of the wall behind the panel
    pan: Vec2,
}

impl Paranoia {
    /// Gather this book's evidence and route its threads. Reads the
    /// reader's already-fresh annotations and the store's link rows once;
    /// the wall is read-only from here on.
    pub fn open(reader: &mut Reader) -> Paranoia {
        let book_fp = reader.book.fingerprint.clone();
        let book_title = reader.book.title.clone();
        let page_count = reader.page_count.max(1);
        let salt = egui::util::hash(&book_fp);

        // group the annotations by spread — page 1 stands alone, then
        // (2,3), (4,5)…, a lone even last page hangs on the left
        let mut by_spread: std::collections::BTreeMap<u32, Vec<Annotation>> = Default::default();
        for a in &reader.annotations {
            let s = if a.page <= 1 {
                0
            } else {
                (a.page - 2) / 2 + 1
            };
            by_spread.entry(s).or_default().push(a.clone());
        }

        let mut exhibits: Vec<Exhibit> = Vec::with_capacity(by_spread.len() + 1);
        let mut page_cell: std::collections::HashMap<u32, usize> = Default::default();
        // note id → (cell, its slip's index within the cell)
        let mut note_cell: std::collections::HashMap<String, (usize, usize)> = Default::default();
        for (s, mut anns) in by_spread {
            let mut pages = Vec::with_capacity(2);
            if s == 0 {
                pages.push(1);
            } else {
                let left = 2 * s;
                pages.push(left);
                if 2 * s + 1 <= page_count {
                    pages.push(2 * s + 1);
                }
            }
            for p in &pages {
                page_cell.insert(*p, exhibits.len());
            }
            anns.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
            for (idx, a) in anns.iter().enumerate() {
                note_cell
                    .entry(a.id.clone())
                    .or_insert((exhibits.len(), idx));
            }
            exhibits.push(Exhibit { pages, anns });
        }

        let mut threads: Vec<Thread> = Vec::new();
        let mut badges: Vec<Badge> = Vec::new();
        let mut seen: std::collections::HashSet<(String, String)> = Default::default();

        // link rows born of this book's notes
        let rows = with_store(&reader.store, |s| s.links_of_book(reader.book.id))
            .unwrap_or_default();
        for (src, _link_id, target) in rows {
            let Some(&(cell, note)) = note_cell.get(&src) else {
                continue; // its note is gone or lives elsewhere
            };
            match route_target(
                &src,
                &target,
                &book_fp,
                &reader.store,
                &page_cell,
                &note_cell,
                &mut seen,
            ) {
                Some(Route::Pin { cell: to, note: to_note }) => threads.push(Thread {
                    from: cell,
                    from_note: Some(note),
                    to: Target::Pin { cell: to, note: to_note },
                    seed: salt ^ egui::util::hash((format!("{target:?}").as_str(), &src)),
                }),
                Some(Route::Badge { label }) => badges.push(Badge {
                    cell,
                    label,
                    jump: None,
                    incoming: false,
                }),
                None => {}
            }
        }

        // ext notes: the target lives inside the anchor itself
        for a in &reader.annotations {
            let Some(target) = a.anchor.ext_target() else {
                continue;
            };
            let Some(&(cell, note)) = note_cell.get(&a.id) else {
                continue;
            };
            match route_target(
                &a.id,
                target,
                &book_fp,
                &reader.store,
                &page_cell,
                &note_cell,
                &mut seen,
            ) {
                Some(Route::Pin { cell: to, note: to_note }) => threads.push(Thread {
                    from: cell,
                    from_note: Some(note),
                    to: Target::Pin { cell: to, note: to_note },
                    seed: salt ^ egui::util::hash((format!("{target:?}").as_str(), a.id.as_str())),
                }),
                Some(Route::Badge { label }) => badges.push(Badge {
                    cell,
                    label,
                    jump: None,
                    incoming: false,
                }),
                None => {}
            }
        }

        // threads from the outside in, as badges on the receiving photo
        let incoming: Vec<Badge> = reader
            .incoming
            .iter()
            .flat_map(|(to_page, rows)| {
                let cell = page_cell.get(to_page).copied();
                rows.iter().filter_map(move |r| {
                    Some(Badge {
                        cell: cell?,
                        label: format!("⇠ {} p.{}", r.src_book_title, r.from_page),
                        jump: Some((r.src_book_fp.clone(), r.from_page)),
                        incoming: true,
                    })
                })
            })
            .collect();

        // a photo crowded with badges folds them: two shown, the fold's
        // hover lists the rest
        let mut merged = incoming;
        merged.append(&mut badges);
        merged.sort_by(|a, b| a.cell.cmp(&b.cell).then(b.incoming.cmp(&a.incoming)));
        let mut folded: Vec<Badge> = Vec::new();
        for group in merged.chunk_by(|a, b| a.cell == b.cell) {
            if group.len() <= 3 {
                folded.extend_from_slice(group);
            } else {
                folded.extend_from_slice(&group[..2]);
                folded.push(Badge {
                    cell: group[0].cell,
                    label: format!("+{} …", group.len() - 2),
                    jump: group.iter().skip(2).find_map(|b| b.jump.clone()),
                    incoming: true,
                });
            }
        }

        Paranoia {
            exhibits,
            threads,
            badges: folded,
            book_title,
            book_fp,
            id_salt: salt,
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }

    /// Paint the wall; true = the wall is dismissed (a click jumped or Esc).
    pub fn show(&mut self, reader: &mut Reader, ui: &mut Ui) -> bool {
        crate::theme::paint_canvas(ui);
        let full = ui.max_rect();
        let ctx = ui.ctx();

        // the wall lives on thumbnails; give them room beyond the reader's
        // link-card count so a big wall never evicts itself mid-render
        reader.poll_thumbs(ctx, 1024);

        // ---- zoom & pan, in the desk's own tongue ---------------------
        // ctrl+wheel / ctrl +,- scale; the wheel scrolls; space+drag and
        // middle-drag pan; ctrl+0 snaps back to fit
        ui.input(|i| {
            if !i.modifiers.ctrl {
                return;
            }
            if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                self.zoom = (self.zoom * 1.15).min(3.0);
            }
            if i.key_pressed(egui::Key::Minus) {
                self.zoom = (self.zoom / 1.15).max(0.55);
            }
            if i.key_pressed(egui::Key::Num0) {
                self.zoom = 1.0;
                self.pan = Vec2::ZERO;
            }
        });
        let zd = ui.input(|i| i.zoom_delta());
        if zd != 1.0 {
            self.zoom = (self.zoom * zd).clamp(0.55, 3.0);
        }
        let scroll = ui.input(|i| i.smooth_scroll_delta());
        // pan with the wheel only when the wheel isn't turning the zoom,
        // exactly as the desk does
        if zd == 1.0 && scroll != Vec2::ZERO {
            self.pan += scroll;
        }
        let (space_down, drag_delta, primary_down, middle_down) = ui.input(|i| {
            (
                i.key_down(egui::Key::Space),
                i.pointer.delta(),
                i.pointer.primary_down(),
                i.pointer.middle_down(),
            )
        });
        if (space_down && primary_down || middle_down) && drag_delta != Vec2::ZERO {
            self.pan += drag_delta;
        }

        let n = self.exhibits.len();
        let title_font = FontId::new(
            13.0,
            FontFamily::Name(crate::theme::TYPEWRITER_FONT_FAMILY.into()),
        );
        let hint_font = FontId::proportional(10.0);
        let header_x = full.left() + 16.0;
        let zoom_label = if self.zoom != 1.0 {
            format!(" · {:.0}%", self.zoom * 100.0)
        } else {
            String::new()
        };
        if n == 0 {
            ui.painter().text(
                pos2(header_x, full.top() + 10.0),
                Align2::LEFT_TOP,
                &self.book_title,
                title_font,
                Color32::from_rgb(196, 192, 184),
            );
            ui.painter().text(
                full.center_top() + vec2(0.0, 46.0),
                Align2::CENTER_TOP,
                "no annotated spreads yet — mark the book first",
                crate::theme::note_font(),
                Color32::from_rgb(120, 118, 112),
            );
            return esc_pressed(ui);
        }

        // header: the case file's spine
        ui.painter().text(
            pos2(header_x, full.top() + 10.0),
            Align2::LEFT_TOP,
            &format!("{} · {} EXHIBITS{}", self.book_title.to_uppercase(), n, zoom_label),
            title_font,
            Color32::from_rgb(208, 204, 196),
        );
        ui.painter().text(
            pos2(full.right() - 16.0, full.top() + 12.0),
            Align2::RIGHT_TOP,
            "ctrl+wheel zoom · wheel scrolls · click a photo to open · Esc to leave",
            hint_font,
            Color32::from_rgb(120, 118, 112),
        );

        // ---- geometry: the fit size under the law, then the zoom ------
        let (cols, rows) = wall_grid(n);
        let ppp = ctx.pixels_per_point();
        let region = Rect::from_min_max(
            pos2(full.left() + 20.0, full.top() + 38.0),
            pos2(full.right() - 20.0, full.bottom() - 18.0),
        );
        if region.width() < 60.0 || region.height() < 60.0 {
            return esc_pressed(ui);
        }
        let gap = 10.0;
        let fit_w = (region.width() / 2.0).min(region.height() * 1.4);
        let base_w = fit_w.min((region.width() - gap * (cols - 1) as f32) / cols as f32);
        let base_h = base_w
            .min((region.height() - gap * (rows - 1) as f32) / rows as f32)
            .min(base_w * 0.9);
        if base_w < 40.0 || base_h < 30.0 {
            return esc_pressed(ui);
        }
        let tile_w = base_w * self.zoom;
        let tile_h = base_h * self.zoom;
        let grid_w = tile_w * cols as f32 + gap * (cols - 1) as f32;
        let grid_h = tile_h * rows as f32 + gap * (rows - 1) as f32;
        // keep at least one tile of the wall in reach however far one drifts
        self.pan.x = self.pan.x.clamp(-(grid_w / 2.0 + tile_w), grid_w / 2.0 + tile_w);
        self.pan.y = self.pan.y.clamp(-(grid_h / 2.0 + tile_h), grid_h / 2.0 + tile_h);
        let origin = pos2(
            region.center().x - grid_w / 2.0 - self.pan.x,
            region.center().y - grid_h / 2.0 - self.pan.y,
        );

        let pad = (tile_w * 0.06).clamp(3.0, 9.0);
        let zone_h = (tile_h * 0.30).clamp(14.0, 80.0).min(tile_h * 0.5);
        // thumbnails render at the slot's true pixel size (clamped), so a
        // big wall stays sharp and a small one stays cheap
        let page_quality = ((tile_w - pad * 2.0) / 2.0 * ppp).clamp(96.0, 1024.0) as u32;

        // ---- geometry pass: every cell's tile, photo and pin ----------
        const CULL: f32 = 80.0; // paint a little past the edges, to be safe
        let mut at: Vec<Option<(Rect, Rect, Pos2)>> = Vec::with_capacity(n);
        for i in 0..n {
            let col = i % cols;
            let row = i / cols;
            let tile = Rect::from_min_size(
                pos2(
                    origin.x + col as f32 * (tile_w + gap),
                    origin.y + row as f32 * (tile_h + gap),
                ),
                vec2(tile_w, tile_h),
            );
            if !tile.expand(CULL).intersects(region) {
                at.push(None);
                continue;
            }
            let photo_h = (tile_h - zone_h - pad - 2.0).max(10.0);
            let photo = Rect::from_min_size(
                pos2(tile.left() + pad, tile.top() + pad),
                vec2(tile_w - pad * 2.0, photo_h),
            );
            let rot = Rot2::from_angle(tilt_for((self.id_salt, i)));
            let pin = photo.center() + rot * vec2(0.0, -photo.height() / 2.0);
            at.push(Some((tile, photo, pin)));
        }

        // ---- pins for the threads: card pins where a slip is visible --
        let mut card_pins: std::collections::HashMap<(usize, usize), Pos2> = Default::default();
        let mut hovered: Option<usize> = None;

        for i in 0..n {
            let Some((tile, photo, pin)) = at[i] else { continue };
            let exhibit = &self.exhibits[i];

            // a stable, gentle tilt — every visit the photo hangs the same
            let rot = Rot2::from_angle(tilt_for((self.id_salt, i)));

            // pages, pin and shadow: painted through a short-lived painter
            // so the mutable passes (slips, badges) stay possible
            {
                let painter = ui.painter();

                // the desk shadow beneath the hanging photo
                painter.rect_filled(
                    photo.translate(vec2(3.0, 4.0)),
                    2.0,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 70),
                );

                // both pages, contain-fit into their half slots, tilted as one sheet
                let slots: Vec<Rect> = if exhibit.pages.len() == 2 {
                    let half_w = photo.width() / 2.0 - 2.0;
                    let half_h = photo.height();
                    vec![
                        Rect::from_min_size(photo.min, vec2(half_w, half_h)),
                        Rect::from_min_size(
                            pos2(photo.min.x + half_w + 4.0, photo.min.y),
                            vec2(half_w, half_h),
                        ),
                    ]
                } else {
                    vec![photo]
                };
                for (slot, page) in slots.iter().zip(&exhibit.pages) {
                    match reader.thumb_for(&self.book_fp, *page, page_quality) {
                        Some(tex) => {
                            let ts = tex.size_vec2();
                            let s = (slot.width() / ts.x).min(slot.height() / ts.y);
                            let draw = Rect::from_center_size(slot.center(), ts * s);
                            draw_tilted(painter, &tex, draw, photo.center(), rot);
                        }
                        None => {
                            // developing: a dim negative until pdfium answers
                            painter.rect_filled(*slot, 2.0, Color32::from_rgb(52, 54, 58));
                            painter.text(
                                slot.center(),
                                Align2::CENTER_CENTER,
                                format!("p. {page}"),
                                FontId::proportional(9.0),
                                Color32::from_rgb(130, 132, 136),
                            );
                        }
                    }
                }

                // the pin the photo hangs from: red head, tiny catch-light
                painter.circle_filled(
                    pin,
                    (photo.height() * 0.05).clamp(2.0, 3.6),
                    crate::theme::PIN_RED,
                );
                painter.circle_filled(
                    pin - vec2(0.7, 0.7),
                    (photo.height() * 0.025).clamp(1.0, 1.5),
                    Color32::from_rgb(255, 200, 200),
                );
            }

            // ---- the notes, as themselves ---------------------------------
            let zone = Rect::from_min_max(
                pos2(tile.left() + pad, tile.bottom() - pad - zone_h),
                pos2(tile.right() - pad, tile.bottom() - pad),
            );
            if let Some(page) = paint_slips(
                ui,
                self.id_salt,
                i,
                &exhibit.anns,
                zone,
                &mut card_pins,
                &mut hovered,
            ) {
                reader.go_to_page(reader.anchor_for_mode(page, reader.facing));
                return true;
            }

            // badges pinned at the photo's top-right corner
            let cell_badges: Vec<&Badge> = self.badges.iter().filter(|b| b.cell == i).collect();
            if !cell_badges.is_empty() {
                let painter = ui.painter();
                let mut by = photo.top() + 4.0;
                for (k, badge) in cell_badges.iter().enumerate() {
                    if k >= 2 {
                        break;
                    }
                    let edge = if badge.incoming {
                        Color32::from_rgb(96, 110, 128)
                    } else {
                        Color32::from_rgb(150, 74, 74)
                    };
                    let galley = painter.layout_no_wrap(
                        badge.label.clone(),
                        FontId::proportional(8.5),
                        Color32::from_rgb(200, 196, 188),
                    );
                    let w = (galley.size().x + 14.0).min(tile_w - 10.0);
                    let rect = Rect::from_min_size(
                        pos2(photo.right() - w - 3.0, by),
                        vec2(w, galley.size().y + 5.0),
                    );
                    painter.rect_filled(
                        rect,
                        2.0,
                        Color32::from_rgba_unmultiplied(18, 19, 22, 225),
                    );
                    painter.rect_filled(
                        Rect::from_min_size(rect.min, vec2(2.5, rect.height())),
                        1.0,
                        edge,
                    );
                    painter.galley(
                        pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0),
                        galley,
                        Color32::from_rgb(200, 196, 188),
                    );
                    let resp =
                        ui.interact(rect, Id::unique((self.id_salt, "badge", i, k)), Sense::click())
                            .on_hover_text(badge.label.clone());
                    if resp.clicked() {
                        if let Some((bfp, bpage)) = &badge.jump {
                            reader.jump_to_source(bfp, *bpage);
                            return true;
                        }
                    }
                    by += rect.height() + 3.0;
                }
            }

            // the photo answers a click with the spread, opened in the reader
            let resp = ui
                .interact(photo, Id::unique((self.id_salt, "cell", i)), Sense::click())
                .on_hover_ui(|h| {
                    let pages = match exhibit.pages.len() {
                        2 => format!("pp. {}–{}", exhibit.pages[0], exhibit.pages[1]),
                        _ => format!("p. {}", exhibit.pages[0]),
                    };
                    h.weak(format!(
                        "{pages} · {} note{} — click to open the spread",
                        exhibit.anns.len(),
                        if exhibit.anns.len() == 1 { "" } else { "s" }
                    ));
                });
            if resp.hovered() {
                hovered = Some(i);
            }
            if resp.clicked() {
                reader.go_to_page(reader.anchor_for_mode(exhibit.anchor_page(), reader.facing));
                return true;
            }
        }

        // ---- threads: slip pin to slip pin, photo pins as fallback ----
        let pin_of = |cell: usize, note: Option<usize>| -> Option<Pos2> {
            let photo = at.get(cell).and_then(|s| s.as_ref().map(|(_, _, p)| *p));
            match note {
                Some(slip) => card_pins.get(&(cell, slip)).copied().or(photo),
                None => photo,
            }
        };
        for t in &self.threads {
            let (Some(from), Some(to)) = (pin_of(t.from, t.from_note), match &t.to {
                Target::Pin { cell, note } => pin_of(*cell, *note),
            }) else {
                continue;
            };
            let to_cell = match &t.to {
                Target::Pin { cell, .. } => *cell,
            };
            // a thread lights up when either of its ends is under the lamp
            let lit = hovered.is_some_and(|h| h == t.from || h == to_cell);
            let color = if lit {
                Color32::from_rgba_unmultiplied(226, 72, 72, 235)
            } else {
                Color32::from_rgba_unmultiplied(226, 72, 72, 120)
            };
            crate::links::hand_dashed_line(ui.painter(), from, to, t.seed, color);
        }

        esc_pressed(ui)
    }
}

// ---------------------------------------------------------------------------
// The notes, as themselves
// ---------------------------------------------------------------------------

/// Flow a cell's notes into its strip: post-its and text-anchored notes as
/// pastel paper cards (desk palette, wobbling ink, a pin at the top edge),
/// marginalia as chalk straight on the wall. Notes that do not fit are a
/// chalk "+N" — zooming the wall makes room for them. Records each laid
/// slip's pin for the threads. Returns the jump wish (a clicked slip's page).
fn paint_slips(
    ui: &Ui,
    salt: u64,
    cell: usize,
    anns: &[Annotation],
    zone: Rect,
    card_pins: &mut std::collections::HashMap<(usize, usize), Pos2>,
    hovered: &mut Option<usize>,
) -> Option<u32> {
    let painter = ui.painter().clone().with_clip_rect(zone);
    let font_size = (zone.height() * 0.24).clamp(4.5, 15.0);
    let note_font = FontId::new(
        font_size,
        FontFamily::Name(crate::theme::NOTE_FONT_FAMILY.into()),
    );
    let leading = font_size * 1.3;
    let pin_r = (font_size * 0.16).clamp(1.2, 2.4);
    let cpad = (font_size * 0.55).clamp(2.0, 6.0);
    let wtxt = (zone.height() * 1.4).clamp(30.0, 240.0);

    let mut x = zone.left();
    let mut y = zone.top();
    let mut shown = 0;
    for (j, ann) in anns.iter().enumerate() {
        let is_slip = !matches!(ann.anchor, Anchor::Margin { .. } | Anchor::TextMargin { .. });
        let ink_w = wtxt.min(zone.right() - x - cpad * 2.0);
        if ink_w < 14.0 {
            break;
        }
        let galley = wall_text(ui, &ann.body, ink_w, if is_slip { POSTIT_INK } else { crate::theme::NOTE_CHALK }, note_font.clone(), leading);
        let card_h = (galley.size().y + cpad * 2.0).min(zone.height());
        let ink_x = x + if zone.right() - x < wtxt + cpad * 2.0 {
            cpad.max((zone.right() - x - ink_w) / 2.0)
        } else {
            cpad
        };
        let card_w = ink_w + cpad * 2.0;
        if x + card_w > zone.right() + 0.5 {
            // wrap to a second row of slips, if there is room below
            x = zone.left();
            y += card_h + 4.0;
            if y + card_h > zone.bottom() + 0.5 {
                break;
            }
        }
        let rect = Rect::from_min_size(pos2(x, y), vec2(card_w.min(zone.right() - x), card_h.min(zone.bottom() - y)));
        if rect.height() < 4.0 || rect.width() < 10.0 {
            break;
        }
        if is_slip {
            let fill = crate::model::paler(crate::model::note_color_parts(&ann.color), 0.22);
            painter.rect_filled(
                rect.translate(vec2(1.5, 2.0)),
                2.0,
                Color32::from_rgba_unmultiplied(0, 0, 0, 55),
            );
            painter.rect_filled(rect, 2.0, Color32::from_rgb(fill[0], fill[1], fill[2]));
            // ink, wobbling off the grid like on the desk
            let wob = vec2(
                (egui::util::hash((ann.id.clone(), "ix")) % 5) as f32 - 2.0,
                (egui::util::hash((ann.id.clone(), "iy")) % 5) as f32 - 2.0,
            ) * (font_size / 14.0);
            painter.galley(
                pos2(ink_x, rect.min.y + cpad) + wob,
                galley,
                POSTIT_INK,
            );
            // the slip's own pin, where a thread may tie itself
            let slip_pin = pos2(rect.center().x, rect.top() + pin_r + 1.0);
            painter.circle_filled(slip_pin, pin_r, crate::theme::PIN_RED);
            card_pins.insert((cell, j), slip_pin);
        } else {
            // marginalia: chalk straight on the wall, no paper
            painter.galley(
                pos2(ink_x, rect.min.y + cpad),
                galley,
                crate::theme::NOTE_CHALK,
            );
        }
        let resp = ui
            .interact(rect, Id::unique((salt, "slip", cell, j)), Sense::click())
            .on_hover_ui(|h| {
                h.vertical(|h| {
                    h.label(egui::RichText::new(&ann.body));
                    h.weak(format!("p. {} · {}", ann.page, kind_name(&ann.anchor)));
                });
            });
        if resp.hovered() {
            *hovered = Some(cell);
        }
        if resp.clicked() {
            return Some(ann.page);
        }
        x += rect.width() + 5.0;
        shown += 1;
    }
    let hidden = anns.len() - shown;
    if hidden > 0 {
        painter.text(
            pos2(zone.right() - 4.0, zone.bottom() - 2.0),
            Align2::RIGHT_BOTTOM,
            format!("+{hidden}"),
            FontId::proportional(8.0),
            Color32::from_rgb(140, 138, 132),
        );
    }
    None
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

/// Re-ink a note galley at the wall's scale.
fn wall_text(
    ui: &Ui,
    text: &str,
    wrap: f32,
    color: Color32,
    font: FontId,
    leading: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: font,
            color,
            line_height: Some(leading),
            ..Default::default()
        },
    );
    job.wrap.max_width = wrap;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Draw a texture in `rect`, all four corners rotated around `center`.
fn draw_tilted(
    painter: &egui::Painter,
    tex: &egui::TextureHandle,
    rect: Rect,
    center: Pos2,
    rot: Rot2,
) {
    let rotate = |p: Pos2| center + rot * (p - center);
    let c0 = rotate(rect.min);
    let c1 = rotate(pos2(rect.max.x, rect.min.y));
    let c2 = rotate(rect.max);
    let c3 = rotate(pos2(rect.min.x, rect.max.y));
    let v = |p: Pos2, uv: Pos2| Vertex {
        pos: p,
        uv,
        color: Color32::WHITE,
    };
    let mut m = Mesh::default();
    m.texture_id = tex.id();
    m.vertices = vec![
        v(c0, pos2(0.0, 0.0)),
        v(c1, pos2(1.0, 0.0)),
        v(c2, pos2(1.0, 1.0)),
        v(c3, pos2(0.0, 1.0)),
    ];
    m.indices = vec![0, 1, 2, 0, 2, 3];
    painter.add(m);
}

/// The exhibit's tilt: quiet, ±2.3°, stable for the life of the wall.
fn tilt_for(key: impl std::hash::Hash) -> f32 {
    (hash01(egui::util::hash((key, "wall-tilt"))) - 0.5) * 0.0803
}

fn hash01(v: u64) -> f32 {
    // the top 24 bits spread across [0,1)
    ((v >> 40) & 0x00ff_ffff) as f32 / 0x00ff_ffff as f32
}

fn kind_name(anchor: &Anchor) -> &'static str {
    match anchor {
        Anchor::PostIt { .. } => "post-it",
        Anchor::Margin { .. } => "marginalia",
        Anchor::TextPin { .. } => "passage note",
        Anchor::TextMargin { .. } => "marginalia",
        Anchor::ExtPostIt { .. } => "ext. note",
        Anchor::ExtTextPin { .. } => "passage note, wired",
    }
}

fn esc_pressed(ui: &Ui) -> bool {
    ui.input(|i| i.key_pressed(egui::Key::Escape))
}

// ---------------------------------------------------------------------------
// The layout law, pinned by tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod law {
    use super::wall_grid;

    #[test]
    fn ladder_runs_in_exact_steps() {
        for k in [1, 2, 3, 4] {
            assert_eq!(wall_grid(k * k * 144), (k * 16, k * 9));
        }
        assert_eq!(wall_grid(144), (16, 9));
        assert_eq!(wall_grid(145), (32, 18));
        assert_eq!(wall_grid(577), (48, 27));
        assert_eq!(wall_grid(1_297), (64, 36));
    }

    #[test]
    fn scaled_examples_bend_downward() {
        assert_eq!(wall_grid(1), (1, 1));
        assert_eq!(wall_grid(2), (2, 1));
        assert_eq!(wall_grid(20), (6, 4));
        assert_eq!(wall_grid(50), (9, 6));
        assert_eq!(wall_grid(100), (13, 8));
        assert_eq!(wall_grid(143), (16, 9));
    }

    /// The one invariant that matters: every exhibit has a pin, the shape
    /// follows the law's column count (√(n·16/9), half-down), rows are just
    /// enough for the rest, and the raggedness is confined to the bottom
    /// edge (a partial last row, never a partial column).
    #[test]
    fn every_n_fits_with_a_bottom_edge_tail_only() {
        for n in 1..1300usize {
            let (c, r) = wall_grid(n);
            assert!(c * r >= n, "grid too small for {n}: {c}x{r}");
            // no partial column: the remainder after whole rows is a
            // bottom-edge tail, never a run of cells hanging past the
            // right edge (the ladder's wholly empty last rows included)
            let full = n / c;
            let tail = n - full * c;
            let used_rows = full + usize::from(tail > 0);
            assert!(r >= used_rows, "not enough rows for {n}: {c}x{r}");
            // rows are *just* enough for n — the surplus spreads took the
            // extra row, not an extra column. (The ladder is allowed its
            // agreed slack: past 144 the shape is sacred and mostly-empty
            // steps are fine.)
            if n < 144 {
                assert!(r <= used_rows, "wasted rows at {n}: {c}x{r}");
            } else {
                assert_eq!(c % 16, 0, "ladder columns must be k·16");
                assert_eq!(r % 9, 0, "ladder rows must be k·9");
            }
            // below 144 the column count follows √(n·16/9) rounded half down
            if n < 144 {
                let ideal = ((n as f32) * 16.0 / 9.0).sqrt();
                if ideal.fract() >= 0.5 {
                    assert_eq!(c, ideal.floor() as usize + 1, "columns at {n}");
                } else {
                    assert_eq!(c, ideal.floor() as usize, "columns at {n}");
                }
            }
        }
        // evidence only ever grows to the right: the column count never
        // shrinks, and on the ladder each step adds rows too
        let mut last_cols = 1usize;
        let mut last_ladder_rows = 1usize;
        for n in 1..10_000usize {
            let (c, r) = wall_grid(n);
            assert!(c >= last_cols, "columns shrank at {n}");
            last_cols = c;
            if n >= 144 {
                assert!(r >= last_ladder_rows, "ladder rows shrank at {n}");
                last_ladder_rows = r;
            }
        }
    }
}
