//! Reader screen: page canvas + annotation layer.
//!
//! Layout model: the page is drawn at some scale; annotations live in
//! *normalized* page coordinates (0..1) so they survive zoom changes.
//! Post-its overlay the page; marginalia hang in a margin strip beside it,
//! with a connector line drawn to their anchor point on the page edge.

use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontId, Key, Pos2, Rect, ScrollArea, Sense, Shape,
    Stroke, Ui, Vec2,
};
use egui::emath::Rot2;
use egui::epaint::TextShape;

use crate::links::{self, LinkDialog};
use crate::model::*;
use crate::pdf::{DocInfo, MappedSpan, RenderJob, RenderResult, spawn_render_worker};
use crate::webimage::Fetched;
use crate::store::SharedStore;

const MARGIN_STRIP_W: f32 = 250.0;
const BAR_H: f32 = 18.0;

/// thumbnail render widths (px): sidebar/card tiles and the picker preview
const THUMB_CARD_Q: u32 = 320;
const THUMB_PREVIEW_Q: u32 = 340;

/// external-page furniture: cold steel instead of the post-it's red pin —
/// a link is a paperclip, not a pin
const EXT_CLIP: Color32 = Color32::from_rgb(96, 110, 128);

/// the laid-page photo's default width on the desk
const EXT_PAGE_W: f32 = 200.0;

/// clones are a touch smaller than a link card
const EXT_CLONE_W: f32 = 150.0;


const EXT_TILT_SEED: &str = "tilt";

fn tilt_angle_for(key: impl std::hash::Hash) -> f32 {
    (hash01(egui::util::hash((key, EXT_TILT_SEED))) - 0.5) * 0.0803
}

#[derive(Clone, Copy, PartialEq)]
pub enum ArmMode {
    PostIt,
    Margin,
    Flag,
    /// external page: pick another library book's page, pin it here
    Link,
    /// external page, web flavor: paste a picture's address, same birth
    WebImage,
    /// external page, whole-site flavor: paste a page's address, its card
    /// image lands (og:image; a generic uniform when the site has none)
    WebPage,
}

/// Which plumbing pulls a web picture: the address already names a picture
/// (one GET), or it names a page whose card image must be fished out first
/// (a text GET, then the picture's GET).
#[derive(Clone, Copy, PartialEq)]
pub enum WebPull {
    Image,
    Page,
}

/// Which web arm the target picker stands on right now.
#[derive(Clone, Copy, PartialEq)]
pub enum PickArm {
    /// a page of a library book
    Page,
    /// a picture pasted by address
    Image,
    /// a web page worn as its card image
    WebPage,
}

/// The target picker for an external-page note: choose the book (search
/// narrows a long library), the page, watch the live preview render —
/// then the note is born, or an existing note is re-targeted.
pub struct LinkPick {
    /// re-targeting an existing link note rather than creating one
    edit: Option<AnnotationId>,
    /// text-linked: the refined words the note was born from (page, span)
    span: Option<(u32, crate::pdf::MappedSpan)>,
    /// point-linked: the pin spot, normalized to the page
    pin: Option<[f32; 2]>,
    /// which arm the picker stands on
    arm: PickArm,
    /// the pasted address (the web arms)
    url: String,
    /// the whole library, loaded once when the picker opens
    all_books: Vec<BookMeta>,
    /// chosen target
    book: Option<BookMeta>,
    page: u32,
    search: String,
    /// the (fingerprint, page) whose preview render is out, and when
    preview_asked: Option<(String, u32, std::time::Instant)>,
    /// the address whose preview fetch is out, and when (the web arms)
    web_asked: Option<(String, std::time::Instant)>,
}

pub struct EditingNote {
    pub id: AnnotationId,
    pub buf: String,
    /// when the editor opened: the pass that opens it is also the pass of
    /// the pointer release that opened it, so a short grace keeps that
    /// very click from being read as an "edit elsewhere" commit
    pub born: std::time::Instant,
}

impl EditingNote {
    fn fresh(id: impl Into<AnnotationId>, buf: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            buf: buf.into(),
            born: std::time::Instant::now(),
        }
    }
}

#[derive(Clone)]
pub struct PageTex {
    pub tex: egui::TextureHandle,
    /// pixel width it was rendered at (for the quality ladder upgrade)
    pub quality: u32,
    /// last frame the desk showed this texture — the eviction key
    pub last_used: std::time::Instant,
}

/// A page the worker could not render (or whose book file would not
/// open): when it last failed and how many tries in a row.
#[derive(Clone, Copy)]
pub struct FailedRender {
    pub at: std::time::Instant,
    pub n: u32,
}

pub struct Reader {
    pub store: SharedStore,
    pub book: BookMeta,
    pub doc_info: Option<DocInfo>,
    pub page: u32, // 1-based
    /// the page last persisted — a watch in show() saves every actual move
    saved_page: u32,
    pub page_count: u32,
    pub zoom: f32,

    page_tex_cache: std::collections::HashMap<u32, PageTex>,
    pub(crate) annotations: Vec<Annotation>,
    /// pan offset of the whole desk (space+drag, wheel) in screen px
    pan: Vec2,
    /// book (facing pages) mode
    pub(crate) facing: bool,
    /// last time the page changed (for the scrub quality ladder)
    last_page_jump: Option<std::time::Instant>,
    /// while a ruler drag is active, keep rendering cheap previews
    scrub_until: Option<std::time::Instant>,
    /// paper grain texture, generated once
    grain: std::collections::HashMap<String, egui::TextureHandle>,
    /// blurred shadow sprite, generated once
    shadow: Option<egui::TextureHandle>,
    /// chapter marks from the pdf outline: (1-based page, title)
    chapter_marks: Vec<(u32, String)>,

    /// wanted renders not yet sent: deduped per page (a lower quality
    /// wish never downgrades a queued one), ordered by priority at send
    render_waiting: Vec<(u32, u32)>,
    /// jobs handed to the worker and not yet answered. The worker is
    /// strictly serial (pdfium renders globally serialized), so one is
    /// the pipe's depth — the backlog lives here in the UI, where the
    /// priorities are known, instead of in a dumb FIFO channel.
    render_sent: usize,
    /// pages that failed to render (or whose book would not open), with the
    /// time of the latest failure and how many failures in a row — the
    /// backoff between auto-retries grows with the count
    render_failed: std::collections::HashMap<u32, FailedRender>,
    /// pages with a render wish out, and when the wish was first made —
    /// drives the loading ring on the placeholder page
    render_asked: std::collections::HashMap<u32, std::time::Instant>,
    /// the page's text layer as line boxes, extracted on demand (worker)
    page_lines: std::collections::HashMap<u32, Vec<crate::pdf::TextLine>>,
    /// pages with a text extraction in flight
    text_pending: std::collections::HashSet<u32>,
    /// live selection drag: (sheet page, normalized start point)
    select_drag: Option<(u32, [f32; 2])>,
    /// a finished selection: (sheet page, normalized rect [x0,y0,x1,y1])
    /// — the raw drag box the worker refines into exact words
    selection: Option<(u32, [f32; 4])>,
    /// the worker's precise answer for the standing selection
    mapped: Option<(u32, crate::pdf::MappedSpan)>,
    /// a refined mapping in flight: (page, the exact rect asked for)
    map_pending: Option<(u32, [f32; 4])>,
    /// an arm button clicked while the mapping was still in flight —
    /// fulfilled the moment the answer lands
    await_arm: Option<ArmMode>,
    /// a mobile-style selection-handle drag: pulling one end of a mapped
    /// passage — either the fresh selection before its note is born, or
    /// a stored note's span afterwards (adjusting the note in place)
    span_drag: Option<SpanDrag>,
    /// the request number of the newest Span job sent: lagging pointer
    /// frames answer a request no longer alive and are refused on arrival
    span_req: u64,
    /// the render worker channel (pdfium lives entirely off the UI thread)
    render_tx: Option<std::sync::mpsc::Sender<RenderJob>>,
    render_rx: Option<std::sync::mpsc::Receiver<RenderResult>>,

    /// armed "click on page to add" mode
    armed: Option<ArmMode>,
    editing: Option<EditingNote>,
    link_dialog: Option<LinkDialog>,
    /// the external-page link picker, while it lives
    link_pick: Option<LinkPick>,
    /// thumbnails of foreign pages, for link cards and the picker:
    /// (fingerprint, page, quality) → texture + last shown
    thumb_cache:
        std::collections::HashMap<(String, u32, u32), (egui::TextureHandle, std::time::Instant)>,
    /// thumbnail renders already requested (never asked twice in vain)
    thumb_asked: std::collections::HashSet<(String, u32, u32)>,
    /// thumbnail renders whose answers are still out
    thumb_inflight: Vec<std::sync::mpsc::Receiver<crate::pdf::ThumbOut>>,
    /// (fingerprint, page, quality) → when its last attempt failed
    thumb_failed: std::collections::HashMap<(String, u32, u32), std::time::Instant>,
    /// web images pulled by address for `Image` link notes: url hash →
    /// texture + last shown. The bytes themselves live in the store's
    /// cache; this holds today's decoded paint.
    image_cache: std::collections::HashMap<String, (egui::TextureHandle, std::time::Instant)>,
    /// web-image fetches already asked (never asked twice in vain)
    image_asked: std::collections::HashSet<String>,
    /// web-image fetches whose answers are still out
    image_inflight:
        Vec<std::sync::mpsc::Receiver<(String, WebPull, std::result::Result<Fetched, String>)>>,
    /// url hash → when its last fetch failed
    image_failed: std::collections::HashMap<String, std::time::Instant>,
    /// library books behind link targets, resolved on demand: fingerprint
    /// → book, or None when the target's book left the library (dead link)
    linked_books: std::collections::HashMap<String, Option<BookMeta>>,
    /// link notes anywhere in the library pointing INTO this book, bucketed
    /// by destination page — the material of the painted clones
    pub(crate) incoming: std::collections::HashMap<u32, Vec<crate::store::IncomingExt>>,
    /// bookmark tabs stuck on the pages' top edges (frosted slip, colored tip)
    flags: Vec<Flag>,
    /// the strip's bookmark shelf, unrolled — folded back to its header
    /// line by the chevron when the space is wanted; a session memory
    flags_shelf_open: bool,
    /// last tip color picked — a real pack: you keep peeling the same flag
    last_flag_color: String,
    /// notes sidebar: every note & marginalia in book order, plus connections
    show_notes_panel: bool,
    /// a just-born note's wish: the strip should center on the newcomer.
    /// Set at birth only when the strip is open, consumed whenever the
    /// newborn's tile is next laid out — never for clicks or reloads.
    strip_focus: Option<crate::model::AnnotationId>,
    /// fresh bottom edge of the toolbar — the film anchors below it
    toolbar_bottom: f32,
    error: Option<String>,
    pub toast_out: Option<String>,
    toast_at: f64,
    /// App-level nav request: (book_id, page) — consumed by App each frame.
    pub pending_jump: Option<(i64, u32)>,
    /// the Paranoia wall, while it is open over this book
    paranoia: Option<crate::paranoia::Paranoia>,
}

    /// One desk marginalia seen by the margin solver.
    #[derive(Clone)]
struct MarginCol {
        id: String,
        dot_y: f32,
        body: String,
        natural_w: f32,
        max_w: f32,
    }

    /// Fit a margin column so chalk boxes never overlap. Remedy one: a box
    /// that overfills the gap to the next dot below reflows wider into the
    /// free desk — fewer rows, shorter box, top still pinned at its dot.
    /// Remedy two: whatever still collides slides down the strip, hanging
    /// from its dot by its thread. Single-row notes are pins: never
    /// widened, never moved, never overlapped — the solve stops at them
    /// and movable notes yield instead. Judged on measured text, fresh
    /// every frame; the original widths live in the notes and are never
    /// written back, so the arrangement reverts by itself once the
    /// crowding goes away.
    fn solve_margin_boxes(
        ui: &egui::Ui,
        content_bottom: f32,
        mut col: Vec<MarginCol>,
    ) -> Vec<(String, f32, f32)> {
        col.sort_by(|a, b| a.dot_y.total_cmp(&b.dot_y));
        let pad = 4.0f32;
        let ink = crate::theme::NOTE_CHALK;
        let n = col.len();

        // remedy one — widen to fit the vertical gap, stepping at row
        // breaks until the box is short enough (or reaches the one-row
        // floor, or the live window edge)
        let mut h = vec![0.0f32; n];
        let mut w = vec![0.0f32; n];
        let mut pin = vec![false; n];
        for i in 0..n {
            let next_y = if i + 1 < n { col[i + 1].dot_y } else { content_bottom };
            let gap = (next_y - col[i].dot_y - pad).max(30.0);
            let g = crate::theme::layout_note(ui, &col[i].body, col[i].natural_w, ink);
            let mut hh = (g.size().y + 8.0).max(42.0);
            let mut rows = g.rows.len();
            let mut ww = col[i].natural_w;
            if rows > 1 && hh > gap {
                while ww < col[i].max_w {
                    ww = (ww + 40.0).min(col[i].max_w);
                    let g2 = crate::theme::layout_note(ui, &col[i].body, ww, ink);
                    hh = (g2.size().y + 8.0).max(42.0);
                    rows = g2.rows.len();
                    if hh <= gap || rows <= 1 {
                        break;
                    }
                }
            }
            h[i] = hh;
            w[i] = ww;
            pin[i] = rows <= 1;
        }

        // the dot of the next single-row pin below — pins bound how far a
        // movable box may reach downward
        let mut next_pin_y = vec![f32::INFINITY; n];
        for i in (0..n).rev() {
            if pin[i] {
                next_pin_y[i] = col[i].dot_y;
            } else if i + 1 < n {
                next_pin_y[i] = next_pin_y[i + 1];
            }
        }

        // remedy two — displacement: walk top to bottom; a movable box
        // hangs from its dot but slides down when crowded, and if it would
        // poke the next pin it defers past it instead (the pin refuses)
        let mut out: Vec<(String, f32, f32)> = Vec::with_capacity(n);
        let mut cursor = f32::NEG_INFINITY;
        let mut deferred: Vec<usize> = Vec::new();
        for i in 0..n {
            if pin[i] {
                out.push((col[i].id.clone(), col[i].dot_y, w[i]));
                cursor = col[i].dot_y + h[i] + pad;
            } else {
                let top = col[i].dot_y.max(cursor);
                if next_pin_y[i] - pad < top + h[i] {
                    deferred.push(i);
                } else {
                    out.push((col[i].id.clone(), top, w[i]));
                    cursor = top + h[i] + pad;
                }
            }
        }
        for i in deferred {
            let top = col[i].dot_y.max(cursor);
            out.push((col[i].id.clone(), top, w[i]));
            cursor = top + h[i] + pad;
        }
        out
    }

impl Reader {
    pub fn open(store: SharedStore, book: BookMeta) -> Reader {
        // rendering happens entirely off the UI thread: one worker per book
        // owns the pdfium handle; the UI paints cached pixels only
        let (render_tx, render_rx) = spawn_render_worker(std::path::PathBuf::from(&book.path));
        // seed the page count from the library scan until the worker reports
        let page_count = book.page_count.unwrap_or(1).max(1);
        let annotations = crate::store::with_store(&store, |s| s.annotations_for_book(book.id))
            .unwrap_or_default();
        let flags = crate::store::with_store(&store, |s| s.flags_for_book(book.id))
            .unwrap_or_default();
        crate::store::with_store(&store, |s| s.touch_opened(book.id)).ok();
        // where the reader last left this book — clamped to what the scan
        // believed this file holds (the file may have changed underneath)
        let remembered =
            crate::store::with_store(&store, |s| s.last_page(book.id))
                .ok()
                .flatten()
                .map(|p| p.min(page_count))
                .unwrap_or(1)
                .max(1);
        // book-view preference
        let facing_pref = {
            let stored = crate::store::with_store(&store, |s| s.get_meta("facing"))
                .ok()
                .flatten()
                .map(|v| v == "1")
                .unwrap_or(false);
            stored || std::env::var("MARGINAL_FACING").ok().as_deref() == Some("1")
        };
        let mut reader = Reader {
            facing: facing_pref,
            store,
            book,
            page: remembered,
            saved_page: remembered,
            page_count,
            zoom: 1.0,
            page_tex_cache: Default::default(),
            doc_info: None,
            annotations,
            pan: Vec2::ZERO,
            last_page_jump: None,
            scrub_until: None,
            grain: Default::default(),
            shadow: None,
            chapter_marks: Vec::new(),
            render_waiting: Vec::new(),
            render_sent: 0,
            render_failed: Default::default(),
            render_asked: Default::default(),
            page_lines: Default::default(),
            text_pending: Default::default(),
            select_drag: None,
            selection: None,
            mapped: None,
            map_pending: None,
            await_arm: None,
            span_drag: None,
            span_req: 0,
            render_tx: Some(render_tx),
            render_rx: Some(render_rx),
            armed: None,
            editing: None,
            link_dialog: None,
            link_pick: None,
            thumb_cache: Default::default(),
            thumb_asked: Default::default(),
            thumb_inflight: Vec::new(),
            image_cache: Default::default(),
            image_asked: Default::default(),
            image_inflight: Vec::new(),
            image_failed: Default::default(),
            thumb_failed: Default::default(),
            linked_books: Default::default(),
            incoming: Default::default(),
            flags,
            last_flag_color: "red".into(),
            flags_shelf_open: true,
            show_notes_panel: false,
            strip_focus: None,
            toolbar_bottom: 0.0,
            error: None,
            toast_out: None,
            toast_at: 0.0,
            pending_jump: None,
            paranoia: None,
        };
        reader.refresh_incoming();
        reader
    }

    /// Toolbar toggle target: the odd (right-hand) page of the spread that
    /// contains p — or p for lone pages. In single mode, p itself.
    pub(crate) fn anchor_for_mode(&self, p: u32, facing: bool) -> u32 {
        let count = self.page_count.max(1);
        if !facing {
            return p.clamp(1, count);
        }
        let p = p.clamp(1, count);
        if p <= 1 {
            1
        } else if p % 2 == 1 {
            p
        } else if p + 1 <= count {
            p + 1
        } else {
            p // lone even last page
        }
    }

    /// Visible sheets in the current mode: left/right slots with book pairing.
    fn spread_pair(&self) -> (Option<u32>, Option<u32>) {
        let p = self.page;
        let count = self.page_count.max(1);
        if !self.facing {
            return (Some(p), None);
        }
        if p <= 1 {
            (None, Some(1))
        } else if p % 2 == 1 {
            (Some(p - 1), Some(p))
        } else if p + 1 <= count {
            (Some(p), Some(p + 1))
        } else {
            (Some(p), None) // lone even last page sits on the left
        }
    }

    /// Counter label for the current view.
    fn page_label(&self) -> String {
        if !self.facing {
            return format!("{}/{}", self.page, self.page_count);
        }
        match self.spread_pair() {
            (Some(l), Some(r)) => format!("{l}–{r} / {}", self.page_count),
            (None, Some(r)) => format!("{r} / {}", self.page_count),
            (Some(l), None) => format!("{l} / {}", self.page_count),
            (None, None) => String::new(),
        }
    }

    pub fn go_to_page(&mut self, page: u32) {
        self.page = self.anchor_for_mode(page.clamp(1, self.page_count.max(1)), self.facing);
        self.last_page_jump = Some(std::time::Instant::now());
    }

    /// Give legacy post-its (anchor-only) a hung card position, and stack
    /// cards on the same side so they don't overlap.
    /// Auto-hug: positions for every post-it card that has no user-set
    /// position in the CURRENT view mode. The card hangs outside whichever
    /// page edge is CLOSEST to its pin (left / right / top / bottom),
    /// stacking outward along that edge. In spread (book) view the spine
    /// side is excluded — left sheets hang {left, top, bottom},
    /// right sheets {right, top, bottom} — so nothing sits in the gutter.
    fn compute_auto_hangs(
        &self,
        page_anns: &[Annotation],
        page_rect: Rect,
        default_size: [f32; 2],
        outer_left: Option<bool>,
    ) -> std::collections::HashMap<String, [f32; 2]> {
        let mut out = std::collections::HashMap::new();
        let pw = page_rect.width().max(1.0);
        let ph = page_rect.height().max(1.0);
        let mut left_stack: Vec<f32> = Vec::new();
        let mut right_stack: Vec<f32> = Vec::new();
        let mut top_stack: Vec<f32> = Vec::new();
        let mut bottom_stack: Vec<f32> = Vec::new();

        // pass 1: register user-placed cards by which margin they occupy
        for ann in page_anns {
            let (card, card_s, size) = match ann.anchor {
                Anchor::PostIt { card, card_s, size, .. }
                | Anchor::TextPin { card, card_s, size, .. }
                | Anchor::ExtPostIt { card, card_s, size, .. }
                | Anchor::ExtTextPin { card, card_s, size, .. } => (card, card_s, size),
                _ => continue,
            };
            let user_slot = if self.facing { card_s } else { card };
            let Some([cx, cy]) = user_slot else { continue };
            let [w, h] = size.unwrap_or(default_size);
            let w_frac = (w / pw).max(0.04);
            let h_frac = (h / ph).max(0.05);
            if cy + h_frac <= 0.07 {
                top_stack.push(cx);
            } else if cy >= 0.93 {
                bottom_stack.push(cx);
            } else if cx + w_frac <= 0.07 {
                left_stack.push(cy);
            } else if cx >= 0.93 {
                right_stack.push(cy);
            }
        }

        // pass 2: hang the rest by nearest allowed edge
        for ann in page_anns {
            // a text note's pin is derived from its passage's middle
            let (pin_pt, card, card_s, size) = match ann.anchor {
                Anchor::PostIt { x, y, card, card_s, size, .. } => ([x, y], card, card_s, size),
                Anchor::TextPin { ref span, card, card_s, size } => {
                    (span.pin(), card, card_s, size)
                }
                Anchor::ExtPostIt { x, y, card, card_s, size, .. } => {
                    ([x, y], card, card_s, size)
                }
                Anchor::ExtTextPin { ref span, card, card_s, size, .. } => {
                    (span.pin(), card, card_s, size)
                }
                _ => continue,
            };
            let user_slot = if self.facing { card_s } else { card };
            match user_slot {
                Some(pos) => {
                    out.insert(ann.id.clone(), pos);
                }
                None => {
                    let [w, h] = size.unwrap_or(default_size);
                    let w = w.max(default_size[0]);
                    let h = h.max(default_size[1]);
                    let w_frac = (w / pw).max(0.04);
                    let h_frac = (h / ph).max(0.05);

                    // nearest edge, spine excluded in book view
                    enum Side {
                        L,
                        R,
                        T,
                        B,
                    }
                    let d_left = pin_pt[0];
                    let d_right = 1.0 - pin_pt[0];
                    let d_top = pin_pt[1];
                    let d_bottom = 1.0 - pin_pt[1];
                    let side = match outer_left {
                        Some(true) => {
                            if d_top <= d_left.min(d_bottom) {
                                Side::T
                            } else if d_bottom <= d_left {
                                Side::B
                            } else {
                                Side::L
                            }
                        }
                        Some(false) => {
                            if d_top <= d_right.min(d_bottom) {
                                Side::T
                            } else if d_bottom <= d_right {
                                Side::B
                            } else {
                                Side::R
                            }
                        }
                        None => {
                            if d_left <= d_right && d_left <= d_top && d_left <= d_bottom {
                                Side::L
                            } else if d_right <= d_top && d_right <= d_bottom {
                                Side::R
                            } else if d_top <= d_bottom {
                                Side::T
                            } else {
                                Side::B
                            }
                        }
                    };

                    match side {
                        Side::L => {
                            let cx = -(w + 18.0) / pw;
                            let cy = stack_along_h(pin_pt[1], &mut left_stack, h_frac);
                            out.insert(ann.id.clone(), [cx, cy]);
                        }
                        Side::R => {
                            let cx = 1.0 + 18.0 / pw;
                            let cy = stack_along_h(pin_pt[1], &mut right_stack, h_frac);
                            out.insert(ann.id.clone(), [cx, cy]);
                        }
                        Side::T => {
                            let cy = -(h + 16.0) / ph;
                            let cx = stack_along_v(pin_pt[0], &mut top_stack, w_frac);
                            out.insert(ann.id.clone(), [cx, cy]);
                        }
                        Side::B => {
                            let cy = 1.0 + 16.0 / ph;
                            let cx = stack_along_v(pin_pt[0], &mut bottom_stack, w_frac);
                            out.insert(ann.id.clone(), [cx, cy]);
                        }
                    }
                }
            }
        }
        out
    }

    /// Minimum card size: ~15 characters wide by 7 lines tall (font-truthful),
    /// including the paper padding.
    fn card_min_size(&self, ui: &Ui) -> [f32; 2] {
        let probe = ui.painter().layout_no_wrap(
            "Hello world 123".to_string(),
            crate::theme::note_font(),
            Color32::TRANSPARENT,
        );
        let min_w = probe.size().x + 2.0 * crate::theme::NOTE_PAD + 4.0;
        let min_h = 7.0 * crate::theme::NOTE_LEADING + 2.0 * crate::theme::NOTE_PAD;
        [min_w.ceil(), min_h]
    }

    fn fetch_annotation(&self, id: &str) -> Option<Annotation> {
        self.annotations.iter().find(|a| a.id == id).cloned()
    }

    fn save_annotation(&mut self, ann: Annotation) {
        crate::store::with_store(&self.store, |s| {
            s.update_annotation(
                &ann.id,
                &ann.body,
                &ann.color,
                ann.page,
                &ann.anchor,
                ann.updated_at,
            )
        })
        .ok();
        if let Some(slot) = self.annotations.iter_mut().find(|a| a.id == ann.id) {
            *slot = ann;
        }
    }

    // ==================================================================
    // Frame entry
    // ==================================================================

    pub fn show(&mut self, ui: &mut Ui, on_back: &mut dyn FnMut()) {
        // swap in page textures the render worker finished off-thread
        self.poll_renders(ui.ctx());
        // same for the foreign-page thumbnails behind external-page notes
        self.poll_thumbs(ui.ctx(), 64);
        // and for the web images behind pasted-image notes
        self.poll_webimages(ui.ctx());

        // ctrl +/-/0 mirror the toolbar's + - and Fit buttons (the same
        // 1.15× steps; 0 = Fit: zoom 1 + pan re-centered). While a note is
        // being typed, keys stay the note's. egui's own gui-zoom shortcut
        // for these keys is switched off app-level, so they scale the
        // page, not the furniture.
        if self.editing.is_none() {
            ui.input(|i| {
                if !i.modifiers.ctrl {
                    return;
                }
                if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                    self.zoom = (self.zoom * 1.15).min(4.0);
                }
                if i.key_pressed(egui::Key::Minus) {
                    self.zoom = (self.zoom / 1.15).max(0.35);
                }
                if i.key_pressed(egui::Key::Num0) {
                    self.zoom = 1.0;
                    self.pan = Vec2::ZERO;
                }
            });
        }

        // Esc drops the selection (notes end their own Esc inside the
        // editor); switching pages drops it too — a passage is of one page
        {
            let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if esc && self.editing.is_none() {
                // the link picker eats Esc first: it closes and drops its
                // held words/spot quietly — nothing else was opened yet
                if self.link_pick.take().is_none() {
                    // a handle drag over a stored note reverts quietly (the
                    // preview never reached the store); a creation drag
                    // drops together with the whole selection
                    if matches!(self.span_drag, Some(SpanDrag::Note { .. })) {
                        self.span_drag = None;
                    } else {
                        self.select_drag = None;
                        self.selection = None;
                        self.mapped = None;
                        self.map_pending = None;
                        self.await_arm = None;
                        self.span_drag = None;
                    }
                }
            }
        }

        // remember where the reader is: every actual move persists once —
        // link jumps and MARGINAL_OPEN specs set go_to_page after open, so
        // the memory never beats an explicit target
        if self.page != self.saved_page {
            self.saved_page = self.page;
            crate::store::with_store(&self.store, |s| s.set_last_page(self.book.id, self.page))
                .ok();
            // a passage is of exactly one page: moving drops the selection
            self.select_drag = None;
            self.selection = None;
            self.mapped = None;
            self.map_pending = None;
            self.await_arm = None;
            self.span_drag = None;
        }

        // error toast (bottom strip)
        if let Some(err) = self.error.clone() {
            egui::Panel::bottom("reader_error")
                .frame(egui::Frame::default().fill(Color32::from_rgb(90, 35, 35)))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("⚠").color(Color32::WHITE));
                        ui.label(egui::RichText::new(&err).color(Color32::WHITE));
                        if ui.small_button("↻ retry").clicked() {
                            // forget every failure: anything still broken
                            // re-fails into the map starting at 4s, and the
                            // rest just comes back — queued wishes survive
                            // and pump the moment the worker is idle
                            self.render_failed.clear();
                            self.error = None;
                        }
                        if ui.small_button("x").clicked() {
                            self.error = None;
                        }
                    });
                });
        }

        // toolbar
        let toolbar = egui::Panel::top("reader_toolbar")
            .frame(crate::theme::panel_frame())
            .show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("← Library").clicked() {
                    on_back();
                }
                ui.separator();

                let facing_label = if self.facing { "📖 ✓" } else { "📖" };
                if ui
                    .button(facing_label)
                    .on_hover_text("facing pages (book view)")
                    .clicked()
                {
                    self.facing = !self.facing;
                    self.page = self.anchor_for_mode(self.page, self.facing);
                    crate::store::with_store(&self.store, |s| {
                        s.set_meta("facing", if self.facing { "1" } else { "0" })
                    })
                    .ok();
                }
                let step = if self.facing { 2 } else { 1 };
                let prev = ui.button("◀").clicked();
                ui.label(self.page_label());
                let next = ui.button("▶").clicked();
                if prev {
                    self.page = self.page.saturating_sub(step).max(1);
                }
                if next {
                    self.page = (self.page + step).min(self.page_count.max(1));
                }

                ui.separator();
                if ui.button("–").clicked() {
                    self.zoom = (self.zoom / 1.15).max(0.35);
                }
                if ui.button("＋").clicked() {
                    self.zoom = (self.zoom * 1.15).min(4.0);
                }
                if ui
                    .button("Fit")
                    .on_hover_text("fit the page to the window, dead center")
                    .clicked()
                {
                    // reset zoom AND drop the pan: fitting with a stale pan
                    // offset parks the fitted page off-screen — the desk
                    // reads as if the pages were lost entirely
                    self.zoom = 1.0;
                    self.pan = Vec2::ZERO;
                }

                ui.separator();
                if ui
                    .button(if self.armed == Some(ArmMode::PostIt) {
                        "📌 click page…"
                    } else {
                        "📌 Post-it"
                    })
                    // the label never mutates to an instruction: with words
                    // held the click births the note from the selection —
                    // said in the hover, never by re-writing the name
                    .on_hover_text("with words held: note born from the selection")
                    .clicked()
                {
                    self.arm_or_text_note(ArmMode::PostIt);
                }
                if ui
                    .button(if self.armed == Some(ArmMode::Margin) {
                        "🗒 click page…"
                    } else {
                        "🗒 Marginalia"
                    })
                    .on_hover_text("with words held: note born from the selection")
                    .clicked()
                {
                    self.arm_or_text_note(ArmMode::Margin);
                }
                if ui
                    .button(if self.armed == Some(ArmMode::Flag) {
                        "🔖 click page…"
                    } else {
                        "🔖 Tab"
                    })
                    .on_hover_text("bookmark tab: sticks on a page's top edge, tip over the edge")
                    .clicked()
                {
                    self.armed = if self.armed == Some(ArmMode::Flag) {
                        None
                    } else {
                        Some(ArmMode::Flag)
                    };
                }
                if ui
                    .button(if self.link_pick.is_some() {
                        "🔗 picking…"
                    } else if self.armed == Some(ArmMode::Link) {
                        "🔗 click page…"
                    } else {
                        "🔗 Ext. page"
                    })
                    .on_hover_text(
                        "with words held: the selection anchors the link. else pin another \
                         library book's page here — clicking the card jumps to that page.",
                    )
                    .clicked()
                {
                    self.arm_or_link();
                }
                if ui
                    .button(if self.link_pick.as_ref().is_some_and(|p| p.arm == PickArm::Image) {
                        "🌐 picking…"
                    } else if self.armed == Some(ArmMode::WebImage) {
                        "🌐 click page…"
                    } else {
                        "🌐 Web image"
                    })
                    .on_hover_text(
                        "with words held: the selection anchors it. else paste a picture's \
                         web address — its image lands here like a page photo and the \
                         library remembers it forever.",
                    )
                    .clicked()
                {
                    self.arm_or_web();
                }
                if ui
                    .button(if self.link_pick.as_ref().is_some_and(|p| p.arm == PickArm::WebPage) {
                        "📰 picking…"
                    } else if self.armed == Some(ArmMode::WebPage) {
                        "📰 click page…"
                    } else {
                        "📰 Web page"
                    })
                    .on_hover_text(
                        "with words held: the selection anchors it. else paste a page's web \
                         address — its card image (og:image) lands here like a page photo; \
                         pages without one wear a generic picture.",
                    )
                    .clicked()
                {
                    self.arm_or_webpage();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(if self.show_notes_panel { "🗒 Notes ×" } else { "🗒 Notes" })
                        .on_hover_text("every note & marginalia, in book order")
                        .clicked()
                    {
                        self.show_notes_panel = !self.show_notes_panel;
                    }
                    ui.label(egui::RichText::new(&self.book.title).weak());
                });
            });
            ui.add_space(4.0);
        });
        // fresh every frame: the film anchors below this edge, since the
        // panel-path layout can hold a stale window size across resizes
        self.toolbar_bottom = toolbar.response.rect.bottom();

        // canvas — full width, always; the strip is pinned UI floating
        // over its right edge. Pages, notes and the dot grid show through
        // its 20% translucency and pan beneath it like anywhere else —
        // but the strip's own contents never scroll or drag: it never
        // moves of its own accord.
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(mut wall) = self.paranoia.take() {
                let done = wall.show(self, ui);
                if done {
                    // a click jumped or Esc left the room
                    ui.ctx().request_repaint();
                } else {
                    self.paranoia = Some(wall);
                }
            } else {
                self.canvas(ui);
                if self.show_notes_panel {
                    self.notes_film(ui);
                }
            }
        });

        // the wall's bell: a quiet lever in the bottom-left corner, outside
        // the reading. The same lever opens the room and shuts it — over
        // both the desk and the wall itself.
        egui::Area::new(egui::Id::unique("paranoia-bell"))
            .anchor(egui::Align2::LEFT_BOTTOM, [14.0, -14.0])
            .show(ui.ctx(), |ui| {
                let label = if self.paranoia.is_some() {
                    "🕸 Paranoia ×"
                } else {
                    "🕸 Paranoia"
                };
                if ui
                    .small_button(label)
                    .on_hover_text(
                        "the wall: every annotated spread with its notes, its threads \
                         and its pointers — click a photo to open the spread",
                    )
                    .clicked()
                {
                    if self.paranoia.is_some() {
                        self.paranoia = None;
                    } else {
                        let wall = crate::paranoia::Paranoia::open(self);
                        self.paranoia = Some(wall);
                    }
                }
            });
    }

    // ==================================================================
    // Canvas
    // ==================================================================

    /// Bottom ruler: floats transparently over the desk (the dot grid shows
    /// through), ~90% of the available width, ticks every 2% of the page
    /// span (longer every 10%), red position bracket, click / drag-scrub.
    fn page_ruler(&mut self, ui: &mut Ui) {
        // same escape as the film strip: the ruler paints in its own layer
        // pinned to the fresh client rect — its clip is fresh every frame,
        // so nothing stale can drag the map off-screen
        let avail = ui.ctx().content_rect();
        let w = avail.width() * 0.9;
        let ruler = Rect::from_min_size(
            pos2(avail.left() + (avail.width() - w) * 0.5, avail.bottom() - 32.0),
            vec2(w, 24.0),
        );
        egui::Area::new(egui::Id::unique("reader-ruler-layer"))
            .order(egui::Order::Middle)
            .fixed_pos(pos2(avail.left(), ruler.top()))
            .show(ui.ctx(), |ui| {
        let ruler_id = egui::Id::unique(("reader-ruler", self.book.id));
        let resp = ui.interact(ruler, ruler_id, Sense::click_and_drag());
        let painter = ui.painter().clone();

        let count = self.page_count.max(1);
        let pad = 10.0;
        let tw = (ruler.width() - 2.0 * pad).max(1.0);
        let fx = |frac: f32| -> f32 { ruler.left() + pad + frac * tw };
        let page_at = |frac: f32| -> u32 {
            (1.0 + frac * (count as f32 - 1.0)).round().clamp(1.0, count as f32) as u32
        };

        let mut pct = 0.0f32;
        while pct <= 100.001 {
            let frac = pct / 100.0;
            let x = fx(frac);
            let major = (pct as i32) % 10 == 0;
            let tick_h = if major { 13.0 } else { 6.0 };
            let tick_c = if major {
                Color32::from_rgb(168, 172, 180)
            } else {
                Color32::from_rgb(112, 116, 124)
            };
            painter.line_segment(
                [pos2(x, ruler.bottom()), pos2(x, ruler.bottom() - tick_h)],
                Stroke::new(1.0, tick_c),
            );
            if major && count > 20 {
                painter.text(
                    pos2(x, ruler.top()),
                    Align2::CENTER_TOP,
                    page_at(frac).to_string(),
                    FontId::proportional(9.0),
                    Color32::from_rgb(150, 154, 162),
                );
            }
            pct += 2.0;
        }

        let marker_pages: Vec<u32> = if self.facing {
            let (l, r) = self.spread_pair();
            [l, r].into_iter().flatten().collect()
        } else {
            vec![self.page]
        };
        let frac_of = |page_no: u32| -> f32 {
            if count > 1 {
                ((page_no as f32 - 1.0) / (count as f32 - 1.0)).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        // chapter marks: thin amber lines, twice the 10% tick height.
        // Fractional stroke width (bright-on-dark + hi-dpi reads fatter),
        // deduped when several chapters share a start page.
        let mut last_chap_x: Option<f32> = None;
        for (chg_page, _title) in self.chapter_marks.iter() {
            if *chg_page > count {
                continue;
            }
            let x = fx(frac_of(*chg_page));
            if last_chap_x.map(|lx| (lx - x).abs() < 1.5).unwrap_or(false) {
                continue;
            }
            // twice the height of everything else on the ruler — exaggerated
            // on purpose: the chapter skeleton should read from across the room
            painter.line_segment(
                [pos2(x, ruler.bottom()), pos2(x, ruler.bottom() - 52.0)],
                Stroke::new(0.6, crate::theme::CHAPTER_MARK),
            );
            last_chap_x = Some(x);
        }

        // current position: a red hairline (0.4pt) centered over the spread
        if let (Some(first), Some(last)) = (marker_pages.first(), marker_pages.last()) {
            let mid_frac = 0.5 * (frac_of(*first) + frac_of(*last));
            let bx = fx(mid_frac);
            painter.line_segment(
                [pos2(bx, ruler.top() + 2.0), pos2(bx, ruler.bottom() - 1.0)],
                Stroke::new(0.4, crate::theme::PIN_RED),
            );
        }

        // page dots: every page holding a post-it shows the pin's red, and
        // every page holding marginalia the margin dot's light blue — both
        // stacked north of the ruler in clear sky. The tallest vertical on
        // the strip is the 52px chapter spike; the dots start above the
        // spike tips, so no line can ever reach them, and the red rides
        // low, blue hovers high, like marginalia floats above its page.
        let (postit_pages, margin_pages, ext_pages) = ruler_page_marks(&self.annotations);
        for page_no in &postit_pages {
            painter.circle_filled(
                pos2(fx(frac_of(*page_no)), ruler.top() - 35.0),
                4.5,
                crate::theme::PIN_RED,
            );
        }
        // link pages ride the post-it lane but in the clip's steel — a page
        // holding both shows a steel dot cored in red
        for page_no in &ext_pages {
            painter.circle_filled(
                pos2(fx(frac_of(*page_no)), ruler.top() - 35.0),
                4.0,
                EXT_CLIP,
            );
        }
        for page_no in &margin_pages {
            painter.circle_filled(
                pos2(fx(frac_of(*page_no)), ruler.top() - 46.0),
                3.0,
                crate::theme::MARGIN_BLUE,
            );
        }

        // bookmark tabs: small colored squares, north of the marginalia
        // circles — the closed-book skyline as tiny tiles, one per flagged
        // page, in its first-planted tab's color
        for (page_no, rgb) in ruler_flag_pages(&self.flags) {
            painter.rect_filled(
                Rect::from_center_size(
                    pos2(fx(frac_of(page_no)), ruler.top() - 56.0),
                    vec2(7.0, 7.0),
                ),
                CornerRadius::same(1),
                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
            );
        }

        if resp.clicked() || resp.dragged() {
            if resp.dragged() {
                self.scrub_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(450));
            }
            if let Some(p) = resp.hover_pos().or(ui.input(|i| i.pointer.interact_pos())) {
                let frac = ((p.x - pad - ruler.left()) / tw).clamp(0.0, 1.0);
                let target = page_at(frac);
                if target != self.page {
                    self.go_to_page(target);
                    ui.ctx().request_repaint();
                }
            }
        }

        if resp.hovered() && !resp.dragged() {
            if let Some(p) = resp.hover_pos() {
                let frac = ((p.x - pad - ruler.left()) / tw).clamp(0.0, 1.0);
                let preview = page_at(frac);
                // nearest chapter mark within reach → title in the chip
                let mut chapter: Option<String> = None;
                for (chg_page, title) in self.chapter_marks.iter() {
                    let dist = (fx(frac_of(*chg_page)) - p.x).abs();
                    if dist < 10.0 {
                        let short: String = title.chars().take(26).collect::<String>();
                        chapter = Some(if title.chars().count() > 26 {
                            format!("{short}…")
                        } else {
                            short
                        });
                        break;
                    }
                }
                let (label, chip_w) = match &chapter {
                    Some(t) => (format!("p.{preview} · {t}"), 12.0 * t.len() as f32 + 34.0),
                    None => (format!("p.{preview}"), 36.0),
                };
                let label_rect = Rect::from_min_size(
                    pos2(
                        ((p.x - chip_w * 0.5).max(ruler.left())).min(ruler.right() - chip_w),
                        ruler.top() - 18.0,
                    ),
                    vec2(chip_w, 15.0),
                );
                painter.rect_filled(
                    label_rect,
                    CornerRadius::same(3),
                    Color32::from_rgb(58, 62, 70),
                );
                painter.text(
                    label_rect.center(),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(9.0),
                    Color32::from_rgb(225, 227, 231),
                );
            }
        }
        });
    }

    fn canvas(&mut self, ui: &mut Ui) {
        // charcoal + dot grid backdrop, behind everything
        crate::theme::paint_canvas(ui);

        // zoom (ctrl+wheel)
        let zd = ui.input(|i| i.zoom_delta());
        if zd != 1.0 {
            self.zoom = (self.zoom * zd).clamp(0.35, 4.0);
        }

        // panning: space+drag anywhere, middle-click drag, wheel
        let editing_active = self.editing.is_some();
        let (space_down, drag_delta, primary_down, middle_down) = ui.input(|i| {
            (
                i.key_down(Key::Space),
                i.pointer.delta(),
                i.pointer.primary_down(),
                i.pointer.middle_down(),
            )
        });
        let pan_now = !editing_active && ((space_down && primary_down) || middle_down);
        if pan_now && drag_delta != Vec2::ZERO {
            self.pan += drag_delta;
        }
        if !editing_active && zd == 1.0 {
            let wheel = ui.input(|i| i.smooth_scroll_delta());
            if wheel != Vec2::ZERO {
                // the pointer over the open strip belongs to the strip:
                // its own ScrollArea consumes the scroll (and scrolls the
                // notes), so the desk must not pan from the same event.
                // (raw pointer test: ui.rect_contains_pointer would check
                // the PANEL's layer, and the pointer rests on the film's
                // Middle layer instead — it is never "contained".)
                let film = self.notes_film_rect(ui.ctx().content_rect());
                let over_strip = self.show_notes_panel
                    && ui.input(|i| {
                        i.pointer
                            .latest_pos()
                            .map(|p| film.contains(p))
                            .unwrap_or(false)
                    });
                if !over_strip {
                    self.pan += wheel;
                }
            }
        }
        if !editing_active && (space_down || middle_down) {
            ui.ctx().set_cursor_icon(if pan_now {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
        }

        // keyboard page nav — NOT while an inline editor is open: the
        // caret's arrows, Home/End and paging belong to the words you're
        // typing. A stray arrow mid-typing would flip the page, arm the
        // quality ladder, and stall the UI thread on a re-render — frozen
        // keystrokes, then the repeat queue flushing as a burst.
        let (pgup, pgdn, home, end) = if editing_active {
            (false, false, false, false)
        } else {
            ui.input(|i| {
                (
                    i.key_pressed(Key::PageUp) || i.key_pressed(Key::ArrowLeft),
                    i.key_pressed(Key::PageDown) || i.key_pressed(Key::ArrowRight),
                    i.key_pressed(Key::Home),
                    i.key_pressed(Key::End),
                )
            })
        };
        let step = if self.facing { 2 } else { 1 };
        if pgup {
            self.page = self.page.saturating_sub(step).max(1);
        }
        if pgdn {
            self.page = (self.page + step).min(self.page_count.max(1));
        }
        if home {
            self.page = 1;
        }
        if end {
            self.page = self.anchor_for_mode(self.page_count.max(1), self.facing);
        }

        let postit_min = self.card_min_size(ui);

        // page geometry from the anchor page (pages share the fit); in book
        // view we also budget the two outer margins so they stay on screen
        let page_pts = self
            .doc_info
            .as_ref()
            .and_then(|d| d.sizes.get(self.page.saturating_sub(1) as usize).copied())
            .unwrap_or((595.0, 842.0));
        let avail_h = ui.available_height() - 24.0;
        let scale_h = (avail_h / page_pts.1).max(0.05) * self.zoom;
        let base_scale = if self.facing {
            let outer_budget = (MARGIN_STRIP_W + 18.0) * 2.0 + 60.0;
            let scale_w = ((ui.available_width() - outer_budget) / (2.0 * page_pts.0)).max(0.02) * self.zoom;
            scale_h.min(scale_w)
        } else {
            scale_h
        };
        let page_size = vec2(page_pts.0 * base_scale, page_pts.1 * base_scale);

        // visible sheets: single = one sheet; book = left+right with a gutter
        let avail = ui.max_rect();
        let gutter = 34.0;
        let y0 = avail.top() + 28.0 + self.pan.y;
        let cx_center = avail.center().x + self.pan.x;

        struct Sheet {
            page_no: u32,
            rect: Rect,
            strip_left: bool, // marginalia hangs on the outer (left) edge
        }
        let mut sheets: Vec<Sheet> = Vec::new();
        if !self.facing {
            sheets.push(Sheet {
                page_no: self.page,
                rect: Rect::from_min_size(
                    pos2(cx_center - page_size.x * 0.5, y0),
                    page_size,
                ),
                strip_left: false,
            });
        } else {
            let (left, right) = self.spread_pair();
            match (left, right) {
                (Some(l), Some(r)) => {
                    let total = page_size.x * 2.0 + gutter;
                    let x0 = cx_center - total * 0.5;
                    sheets.push(Sheet {
                        page_no: l,
                        rect: Rect::from_min_size(pos2(x0, y0), page_size),
                        strip_left: true,
                    });
                    sheets.push(Sheet {
                        page_no: r,
                        rect: Rect::from_min_size(pos2(x0 + page_size.x + gutter, y0), page_size),
                        strip_left: false,
                    });
                    let _ = total;
                }
                (None, Some(r)) => {
                    let x = cx_center + gutter * 0.5;
                    sheets.push(Sheet {
                        page_no: r,
                        rect: Rect::from_min_size(pos2(x, y0), page_size),
                        strip_left: false,
                    });
                }
                (Some(l), None) => {
                    let x = cx_center - gutter * 0.5 - page_size.x;
                    sheets.push(Sheet {
                        page_no: l,
                        rect: Rect::from_min_size(pos2(x, y0), page_size),
                        strip_left: true,
                    });
                }
                (None, None) => {}
            }
        }

        let clicks_enabled = !pan_now;

        // hover bars render in an overlay pass after the sheets, threads
        // and ruler — egui hit-testing favors later widgets, so drawing the
        // bars last guarantees no neighbor can sit on top of them
        let mut hover_bars: Vec<(Annotation, Rect)> = Vec::new();

        // bookmark census: every tabbed page, in book order
        let tabbed: Vec<u32> = {
            let set: std::collections::BTreeSet<u32> =
                self.flags.iter().map(|f| f.page).collect();
            set.into_iter().collect()
        };

        // draw each sheet (annotations ride along, per page). The sky
        // splits at the spine: a book view's left sheet carries the tips
        // of previous pages, the right sheet the future's; single view's
        // one sheet shows the whole sky but its own page's tabs.
        let visible: Vec<u32> = sheets.iter().map(|s| s.page_no).collect();
        let mut sheet_data: Vec<(u32, Rect, Vec<Annotation>)> = Vec::new();
        for sheet in &sheets {
            let skyline: Vec<u32> = if visible.len() <= 1 {
                tabbed.iter().copied().filter(|p| *p != sheet.page_no).collect()
            } else if sheet.strip_left {
                tabbed.iter().copied().filter(|p| *p < sheet.page_no).collect()
            } else {
                tabbed.iter().copied().filter(|p| *p > sheet.page_no).collect()
            };
            let page_anns: Vec<Annotation> = self
                .annotations
                .iter()
                .filter(|a| a.page == sheet.page_no)
                .cloned()
                .collect();
            self.draw_sheet(
                ui,
                sheet.page_no,
                sheet.rect,
                sheet.strip_left,
                &page_anns,
                postit_min,
                clicks_enabled,
                &mut hover_bars,
                &skyline,
            );
            sheet_data.push((sheet.page_no, sheet.rect, page_anns));
        }

        // link overlays across visible sheets
        self.draw_link_overlays(ui, &sheet_data);

        // link picker dialog
        if let Some(mut dialog) = self.link_dialog.take() {
            links::show_dialog(ui.ctx(), self.store.clone(), &mut dialog);
            if !dialog.open {
                if let Some((src, target)) = dialog.result.take() {
                    let res = crate::store::with_store(&self.store, |s| {
                        s.insert_link(&src, &target)
                    });
                    if let Err(e) = res {
                        self.error = Some(format!("could not add the link: {e:#}"));
                    } else if self.show_notes_panel {
                        // strictly on birth: the connection itself has no
                        // tile — the strip centers on the source note the
                        // new link row rides beneath
                        self.scroll_trace(format!("birth: wish set id={} kind=connection", src));
                        self.strip_focus = Some(src);
                    }
                } else {
                    self.link_dialog = Some(dialog);
                }
            }
        }

        // the external-page picker floats last, above everything
        self.draw_link_picker(ui);

        // page ruler: floats transparently over the desk, ~90% window width
        self.page_ruler(ui);
        self.hover_bar_pass(ui, &hover_bars);
    }

    /// Overlay pass: at most one note hover bar (the bar the pointer nearest
    /// sits on), drawn after every desk widget so it can never be covered.
    fn hover_bar_pass(&mut self, ui: &mut Ui, bars: &[(Annotation, Rect)]) {
        for (ann, rect) in bars {
            self.note_hover_bar(ui, ann, *rect);
        }
    }

    /// One physical page on the desk: shadow, paper, texture, interaction,
    /// pins + cards + marginalia for that page.
    #[allow(clippy::too_many_arguments)]
    fn draw_sheet(
        &mut self,
        ui: &mut Ui,
        page_no: u32,
        page_rect: Rect,
        strip_left: bool,
        page_anns: &[Annotation],
        postit_min: [f32; 2],
        allow_clicks: bool,
        bars: &mut Vec<(Annotation, Rect)>,
        skyline: &[u32],
    ) {
        let tex = self.ensure_page_texture(ui.ctx(), page_no);
        if let Some(tex) = &tex {
            ui.painter().rect_filled(
                page_rect.translate(vec2(6.0, 8.0)),
                CornerRadius::same(2),
                Color32::from_black_alpha(90),
            );
            ui.painter().rect_filled(page_rect, CornerRadius::same(2), Color32::WHITE);
            ui.painter().image(
                tex.id(),
                page_rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            // a cold page: the paper is here, the pixels are on the way.
            // The page stays interactive — placement must not be eaten by
            // the frames where its pixels are still rendering.
            ui.painter().rect_filled(
                page_rect.translate(vec2(6.0, 8.0)),
                CornerRadius::same(2),
                Color32::from_black_alpha(90),
            );
            ui.painter().rect_filled(page_rect, CornerRadius::same(2), Color32::from_rgb(232, 230, 223));
            ui.painter().text(
                page_rect.center(),
                Align2::CENTER_CENTER,
                "…",
                FontId::proportional(20.0),
                Color32::from_rgb(120, 120, 120),
            );
            if self.render_failed.contains_key(&page_no) {
                ui.painter().text(
                    page_rect.center() + vec2(0.0, 18.0),
                    Align2::CENTER_CENTER,
                    "↻ retrying",
                    FontId::proportional(12.0),
                    Color32::from_rgb(150, 145, 135),
                );
            } else if let Some(started) = self.render_asked.get(&page_no) {
                // a wish is out: a small ring fills from 12 o'clock so the
                // desk reads "coming", not "dead". ~5s mental budget —
                // previews land well inside it; past that the ring caps at
                // 90% rather than ever implying done-while-stuck.
                let frac = (started.elapsed().as_secs_f32() / 5.0).min(0.9);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(50));
                paint_fill_ring(
                    ui.painter(),
                    page_rect.center() + vec2(0.0, 24.0),
                    8.0,
                    frac,
                    Color32::from_black_alpha(35),
                    Color32::from_rgb(70, 110, 140),
                );
            }
        }

        // text-anchored marks live under everything the notes paint — the
        // selection preview and any mapped span on this sheet draw first
        let pointer_now = ui.input(|i| i.pointer.hover_pos());
        let sel_rect: Option<[f32; 4]> =
            if self.select_drag.as_ref().map(|(pg, _)| *pg) == Some(page_no) {
                pointer_now.map(|p| {
                    let s = self.select_drag.as_ref().map(|(_, s)| *s).unwrap_or([0.0, 0.0]);
                    let e = norm_page_pt(p, page_rect);
                    [
                        s[0].min(e[0]),
                        s[1].min(e[1]),
                        s[0].max(e[0]),
                        s[1].max(e[1]),
                    ]
                })
            } else {
                self.selection
                    .as_ref()
                    .and_then(|(pg, r)| (*pg == page_no).then(|| *r))
            };
        if let Some(rect) = sel_rect {
            let mapped_now = self
                .mapped
                .as_ref()
                .filter(|(pg, _)| *pg == page_no && self.selection.is_some())
                .map(|(_, s)| s.lines.clone());
            match mapped_now {
                Some(lines) => paint_text_mark(ui.painter(), page_rect, &lines, true),
                None => {
                    if let Some(lines) = self.page_lines.get(&page_no) {
                        let touched = drag_lines(lines, rect);
                        paint_text_mark(ui.painter(), page_rect, &touched, false);
                    }
                }
            }
        }

        // selection handles: creation offers its ends always (a sweep is a
        // deliberate act — nudging costs nothing extra); a stored text
        // note's words offer theirs while the pointer rides them
        let reveal = self.handle_reveal(page_no, page_anns, page_rect, pointer_now, allow_clicks);
        if let Some(rv) = &reveal {
            paint_reveal(ui, page_rect, rv);
            if rv.grab.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            if rv.dragging.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }

        // page interaction: armed hint + creation, PLUS text selection —
        // a left drag over plain paper sweeps the words beneath it (cards
        // and dots sit above and keep their own responses: hit-testing
        // favors later widgets, so ink is never selected through). A bare
        // click on paper clears a standing selection instead of planting.
        let page_id = egui::Id::unique(("reader-page", self.book.id, page_no));
        ui.advance_cursor_after_rect(page_rect);
        let resp = ui.interact(page_rect, page_id, Sense::click_and_drag());

        if self.armed.is_some() {
            if let Some(p) = resp.hover_pos() {
                let hint = match self.armed {
                    Some(ArmMode::PostIt) => "📌 pin here",
                    Some(ArmMode::Margin) => "🗒 place here",
                    Some(ArmMode::Flag) => "🔖 stick here",
                    Some(ArmMode::Link) => "🔗 pick a page…",
                    Some(ArmMode::WebImage) => "🌐 paste it here…",
                    Some(ArmMode::WebPage) => "📰 paste it here…",
                    None => "",
                };
                ui.painter().text(
                    p + vec2(0.0, -14.0),
                    Align2::CENTER_CENTER,
                    hint,
                    FontId::proportional(13.0),
                    Color32::from_rgb(70, 70, 70),
                );
            }
        }
        // the pointer can select here — pull the text layer once
        let has_lines = self.page_lines.contains_key(&page_no);
        if !has_lines && resp.hovered() && allow_clicks {
            self.request_text(page_no);
        }
        // a live handle drag on this page keeps the rest of the page
        // interaction quiet: moving refines, release settles
        let span_drag_here =
            self.span_drag.as_ref().map(|d| d.page()).unwrap_or(u32::MAX) == page_no;
        if allow_clicks && resp.drag_started() {
            // a droplet grab outranks a sweep: pulling an end refines the
            // words instead of starting the search over
            if let Some((grab, front)) =
                reveal.as_ref().and_then(|rv| rv.grab.as_ref().map(|(g, f)| (g.clone(), *f)))
            {
                self.begin_span_drag(page_no, grab, front, resp.hover_pos(), page_rect);
            } else if has_lines {
                if let Some(p) = resp.hover_pos() {
                    self.select_drag = Some((page_no, norm_page_pt(p, page_rect)));
                    self.selection = None;
                    self.mapped = None;
                }
            }
        } else if allow_clicks
            && resp.drag_stopped()
            && !span_drag_here
            && self.select_drag.as_ref().map(|(pg, _)| *pg) == Some(page_no)
        {
            let start = self.select_drag.take().map(|(_, s)| s).unwrap_or([0.0, 0.0]);
            if let Some(p) = resp
                .interact_pointer_pos()
                .or_else(|| resp.hover_pos())
            {
                let e = norm_page_pt(p, page_rect);
                let rect = [
                    start[0].min(e[0]),
                    start[1].min(e[1]),
                    start[0].max(e[0]),
                    start[1].max(e[1]),
                ];
                // a tap, not a sweep: too small to hold words
                if (rect[2] - rect[0]) * page_rect.width() > 6.0
                    || (rect[3] - rect[1]) * page_rect.height() > 6.0
                {
                    self.selection = Some((page_no, rect));
                    self.request_map(page_no, rect);
                    ui.ctx().request_repaint();
                }
            }
        } else if allow_clicks && resp.clicked() && !span_drag_here {
            if self.select_drag.take().is_some()
                || self.selection.take().is_some()
                || self.mapped.take().is_some()
            {
                self.await_arm = None;
            } else if let Some(p) = resp.hover_pos() {
                self.on_page_clicked(p, page_rect, page_no, postit_min);
            }
        }

        // right-click on held words: the quick-create menu (paper only —
        // cards and dots are later widgets and keep their own menus). Mid-
        // sweep or under a live handle drag there is nothing to offer.
        // Bare paper with nothing held offers the create-here menu instead.
        if allow_clicks && !span_drag_here {
            if self.selection.as_ref().map(|(p, _)| *p) == Some(page_no) {
                self.passage_context_menu(&resp, page_no, page_rect, postit_min);
            } else if self.selection.is_none() && self.armed.is_none() {
                self.page_context_menu(&resp, page_no, page_rect, postit_min);
            }
        }

        // a live handle drag rides this page: the pointer's position asks
        // the worker for the nearest boundary against the standing range,
        // and release settles — a stored note then commits its adjusted
        // span in place
        if self.span_drag.as_ref().map(|d| d.page()) == Some(page_no) {
            if allow_clicks && resp.dragged() {
                let args = match self.span_drag.as_ref() {
                    Some(SpanDrag::Create { front, .. }) => self
                        .mapped
                        .as_ref()
                        .filter(|(pg, _)| *pg == page_no)
                        .map(|(_, s)| (*front, s.start, s.end)),
                    Some(SpanDrag::Note { front, preview, .. }) => {
                        Some((*front, preview.start, preview.end))
                    }
                    _ => None,
                };
                let pos = resp
                    .interact_pointer_pos()
                    .or_else(|| resp.hover_pos())
                    .map(|p| norm_page_pt(p, page_rect));
                if let (Some((front, first, last)), Some(pos)) = (args, pos) {
                    self.request_span(page_no, pos, front, first, last);
                }
                ui.ctx().request_repaint();
            }
            if resp.drag_stopped() {
                match self.span_drag.take() {
                    Some(SpanDrag::Create { .. }) => {} // the range already stands
                    Some(SpanDrag::Note { id, orig, preview, .. }) => {
                        self.commit_note_span(&id, &orig, &preview);
                    }
                    None => {}
                }
                ui.ctx().request_repaint();
            }
        }

        // post-its: pins + auto-hugging cards (outer side in book view)
        let auto_hang =
            self.compute_auto_hangs(page_anns, page_rect, postit_min, if strip_left { Some(true) } else { Some(false) });
        for ann in page_anns {
            if matches!(ann.anchor, Anchor::PostIt { .. } | Anchor::TextPin { .. }) {
                let auto = auto_hang.get(&ann.id).copied();
                self.draw_postit(ui, ann, page_rect, auto, bars);
            } else if matches!(ann.anchor, Anchor::ExtPostIt { .. } | Anchor::ExtTextPin { .. }) {
                let auto = auto_hang.get(&ann.id).copied();
                self.draw_ext_link_card(ui, ann, page_rect, auto, bars);
            }
        }
        // the clones: reflections of link notes elsewhere that point at
        // this page — drawn above the local furniture
        self.draw_ext_clones(ui, page_no, page_rect);
        // marginalia: chalk in the outer margin of the spread
        let has_margin_notes = page_anns
            .iter()
            .any(|a| matches!(a.anchor, Anchor::Margin { .. } | Anchor::TextMargin { .. }));
        if has_margin_notes {
            let strip_rect = if strip_left {
                Rect::from_min_size(
                    pos2(page_rect.left() - MARGIN_STRIP_W, page_rect.top()),
                    vec2(MARGIN_STRIP_W, page_rect.height()),
                )
            } else {
                Rect::from_min_size(
                    pos2(page_rect.right(), page_rect.top()),
                    vec2(MARGIN_STRIP_W, page_rect.height()),
                )
            };
            // margin solver: chalk boxes may not overlap. Remedy one: an
            // overfilling box reflows wider into the free desk — fewer
            // rows, shorter box, top still pinned at its dot. Remedy two:
            // whatever still collides slides down the strip, hanging from
            // its dot by its thread. Single-row notes are pins: never
            // widened, never moved, never overlapped — the solve stops at
            // them. Measured fresh every frame; the widened shape is
            // view-layer state, so everything reverts by itself.
            let mut solved: std::collections::HashMap<String, (f32, f32)> =
                std::collections::HashMap::new();
            if has_margin_notes {
                let content = ui.ctx().content_rect();
                let cols: Vec<MarginCol> = page_anns
                    .iter()
                    .filter_map(|ann| {
                        // a geometric note keeps its stored dot height; a
                        // note born from words derives its dot from the
                        // line holding the span's last word
                        let dot_frac = match &ann.anchor {
                            Anchor::Margin { y } => *y,
                            Anchor::TextMargin { span } => span.margin_y(),
                            _ => return None,
                        };
                        let natural_w = strip_rect.width() - 12.0;
                        // room to widen: outward from the page, bounded by
                        // the live window edge
                        let max_w = if strip_left {
                            strip_rect.left() + 4.0 + natural_w - (content.left() + 8.0)
                        } else {
                            content.right() - 8.0 - (strip_rect.left() + 4.0)
                        };
                        Some(MarginCol {
                            id: ann.id.clone(),
                            dot_y: strip_rect.top() + dot_frac * page_rect.height(),
                            body: if ann.body.is_empty() {
                                "…".to_string()
                            } else {
                                ann.body.clone()
                            },
                            natural_w,
                            max_w: max_w.max(natural_w),
                        })
                    })
                    .collect();
                for (id, top, width) in solve_margin_boxes(ui, content.bottom(), cols) {
                    solved.insert(id, (top, width));
                }
            }
            for ann in page_anns {
                if matches!(ann.anchor, Anchor::Margin { .. } | Anchor::TextMargin { .. }) {
                    let place = solved.get(&ann.id).copied();
                    self.draw_margin_note(ui, ann, strip_rect, page_rect, bars, place);
                }
            }
        }

        // bookmark tabs: frosted slips with colored tips hanging on the
        // page's top edge (drawn after the notes; they ride the same pass)
        self.draw_flags(ui, page_no, page_rect, skyline);
    }

    fn ensure_page_texture(&mut self, ctx: &egui::Context, page_no: u32) -> Option<egui::TextureHandle> {
        // the ladder lives in ASKING, not rendering: the UI thread never
        // rasterizes. Whatever is cached shows right away (a preview after
        // a fast scrub, full pixels after a settle); a cold page shows
        // blank paper until the worker answers, usually within a beat.
        let now = std::time::Instant::now();
        let scrub_recent = self
            .scrub_until
            .map(|t| now < t)
            .unwrap_or(false)
            || self
                .last_page_jump
                .map(|t| now.duration_since(t) < std::time::Duration::from_millis(320))
                .unwrap_or(false);
        let full_q: u32 = (ctx.pixels_per_point() * 1.7)
            .max(1100.0)
            .min(2000.0) as u32;
        // Cold pages take their first beat at preview quality: a 520px
        // render is ~5x faster than a full one, so the page lands instead
        // of sitting on "…" (a dense RPG page takes seconds at full
        // quality). The cached preview then upgrades to full through the
        // cache path below — the same ladder the scrub window already
        // rides.
        let target_q = if scrub_recent || self.page_tex_cache.get(&page_no).is_none() {
            full_q.min(520)
        } else {
            full_q
        };

        if let Some(t) = self.page_tex_cache.get_mut(&page_no) {
            t.last_used = now;
            if t.quality >= target_q {
                return Some(t.tex.clone());
            }
            // a cached (preview) page shows now while its upgrade is asked
            let tex = t.tex.clone();
            self.request_render(page_no, target_q);
            return Some(tex);
        }
        // cold page: ask the worker, show paper until it answers
        self.request_render(page_no, target_q);
        None
    }

    /// Blurred shadow sprite: radial gaussian alpha, tinted at draw time.
    fn ensure_shadow(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        if let Some(t) = &self.shadow {
            return t.clone();
        }
        let s = 160usize;
        let c = (s as f32 - 1.0) / 2.0;
        let sigma = 30.0f32;
        let mut px = Vec::with_capacity(s * s * 4);
        for y in 0..s {
            for x in 0..s {
                let dx = x as f32 - c;
                let dy = y as f32 - c;
                let d2 = dx * dx + dy * dy;
                let p = (-(d2) / (2.0 * sigma * sigma)).exp();
                let a = (255.0 * 0.36 * p) as u8;
                px.extend([0u8, 0, 0, a]);
            }
        }
        let ci = egui::ColorImage::from_rgba_unmultiplied([s, s], &px);
        let tex = ctx.load_texture("marginal-shadow", ci, egui::TextureOptions::LINEAR);
        self.shadow = Some(tex.clone());
        tex
    }

    /// Procedural paper-grain tile, per note color: card color with baked
    /// luminance wobble and sparse flecks — OPAQUE, so the paper is solid.
    fn ensure_grain(&mut self, ctx: &egui::Context, color: [u8; 3]) -> egui::TextureHandle {
        let key = format!("{},{},{}", color[0], color[1], color[2]);
        if let Some(t) = self.grain.get(&key) {
            return t.clone();
        }
        let size = 96usize;
        let mut state: u32 = 0x1234_5678
            ^ ((color[0] as u32) << 16)
            ^ ((color[1] as u32) << 8)
            ^ (color[2] as u32);
        let mut px = Vec::with_capacity(size * size * 4);
        for _ in 0..size * size {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = (state >> 24) as u8;
            let mut f = 1.0 + (r as f32 / 255.0 - 0.5) * 0.055;
            if r < 24 {
                f *= 0.94; // sparse darker fleck
            } else if r > 240 {
                f *= 1.02; // papery highlight
            }
            let c = tinted(color, f);
            px.extend([c.r(), c.g(), c.b(), 255]);
        }
        let ci = egui::ColorImage::from_rgba_unmultiplied([size, size], &px);
        let tex = ctx.load_texture(format!("marginal-grain-{key}"), ci, egui::TextureOptions::NEAREST_REPEAT);
        self.grain.insert(key, tex.clone());
        tex
    }

    fn on_page_clicked(
        &mut self,
        p: Pos2,
        page_rect: Rect,
        page_no: u32,
        default_size: [f32; 2],
    ) {
        let Some(mode) = self.armed else { return };
        let nx = ((p.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
        let ny = ((p.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);
        self.place_at(mode, page_no, page_rect.width(), [nx, ny], default_size);
    }

    /// Where a birth lands once its mode decides — the armed click's one
    /// step, driven with no arming by the paper's right-click "create
    /// here" menu. A tab takes its page's address; a link records the pin
    /// and opens its picker; everything else spawns at the point.
    fn place_at(
        &mut self,
        mode: ArmMode,
        page_no: u32,
        page_w: f32,
        at: [f32; 2],
        default_size: [f32; 2],
    ) {
        // a tab doesn't take a chosen spot: it takes its page's address —
        // the page's precise percentage along the top edge, the same math
        // as the ruler. A second tab on the same page hugs the first,
        // stepping right with a tiny gap (an exceptional spot that still
        // vaguely signifies the page's station), and the far ends nudge
        // themselves inward just enough to stay fully on the sheet.
        if mode == ArmMode::Flag {
            let now = now_secs();
            let cw = tab_ribbon_w(page_w);
            let k = self.flags.iter().filter(|f| f.page == page_no).count();
            let x = flag_station_x(page_no, self.page_count, page_w, cw, k);
            let flag = Flag {
                id: uuid::Uuid::new_v4().to_string(),
                page: page_no,
                x,
                color: self.last_flag_color.clone(),
                label: String::new(),
                created_at: now,
                updated_at: now,
            };
            crate::store::with_store(&self.store, |s| s.insert_flag(self.book.id, &flag)).ok();
            // spawn straight into in-place editing, exactly like a fresh post-it
            self.editing = Some(EditingNote::fresh(flag.id.clone(), String::new()));
            self.flags.push(flag);
            // the strip reads in book order — keep the vec there after
            // every in-session mutation (stable sort keeps sibling order)
            self.flags.sort_by_key(|f| f.page);
            self.armed = None;
            return;
        }

        // a link note doesn't take its spot yet: the click only records
        // where the pin will go — the target picker decides first, and
        // confirming births the note there
        if mode == ArmMode::Link {
            self.open_link_picker(None, Some(at), None, PickArm::Page);
            return;
        }
        if mode == ArmMode::WebImage {
            self.open_link_picker(None, Some(at), None, PickArm::Image);
            return;
        }
        if mode == ArmMode::WebPage {
            self.open_link_picker(None, Some(at), None, PickArm::WebPage);
            return;
        }

        let [nx, ny] = at;
        let anchor = match mode {
            ArmMode::PostIt => Anchor::PostIt {
                x: nx,
                y: ny,
                card: None,
                card_s: None,
                size: Some(default_size),
            },
            ArmMode::Margin => Anchor::Margin { y: ny },
            // tabs and links already returned above
            ArmMode::Flag => unreachable!("flag placement returns early"),
            ArmMode::Link | ArmMode::WebImage | ArmMode::WebPage => {
                unreachable!("link placement opens the picker first")
            }
        };
        self.spawn_annotation(page_no, anchor);
    }

    // ==================================================================
    // Bookmark tabs
    // ==================================================================

    /// Bookmark tabs for one sheet. A tab never takes a chosen spot: its
    /// primary sits at the page's address — the page's precise percentage
    /// along the top edge, the same math as the ruler — with siblings
    /// hugging right in tiny steps; the far ends nudge inward just enough
    /// to stay on the sheet. There is no drag: a tab never moves; peel
    /// (delete) and re-stick instead. `skyline` lists the non-visible
    /// pages whose tabs contribute only their tip over this edge (in book
    /// view the left sheet gets previous pages, the right gets future's);
    /// hovering a tip confesses the name vertically in white chalk.
    fn draw_flags(&mut self, ui: &mut Ui, page_no: u32, page_rect: Rect, skyline: &[u32]) {
        let inert = self.armed.is_none();
        let count = self.page_count.max(1);
        let cw = tab_ribbon_w(page_rect.width());
        let body = tab_body_len(page_rect.height());
        let tip = tab_tip_len(body);
        let edge = page_rect.top();
        let ink = |sz: f32| {
            FontId::new(
                sz,
                egui::FontFamily::Name(crate::theme::NOTE_FONT_FAMILY.into()),
            )
        };

        // the sky: other pages' tabs, tip-only, at their stations
        for sky_page in skyline {
            let mut tabs: Vec<Flag> = self
                .flags
                .iter()
                .filter(|f| f.page == *sky_page)
                .cloned()
                .collect();
            tabs.sort_by_key(|f| f.created_at);
            for (k, flag) in tabs.iter().enumerate() {
                let xc = page_rect.left()
                    + flag_station_x(*sky_page, count, page_rect.width(), cw, k)
                        * page_rect.width();
                let tilt = (str_hash01(&flag.id) * 2.0 - 1.0) * 0.038;
                let rgb = crate::model::flag_rgb(&flag.color);
                paint_tab_tip(ui, rgb, pos2(xc, edge), cw, tip, tilt, false);
                if flag.label.trim().is_empty() {
                    continue; // a blank tab has nothing to say
                }
                let hb = Rect::from_min_max(
                    pos2(xc - cw * 0.5 - 3.0, edge - tip - 3.0),
                    pos2(xc + cw * 0.5 + 3.0, edge + 3.0),
                );
                let hid = egui::Id::unique(("flag-tip", self.book.id, flag.id.clone()));
                let resp = ui
                    .interact(hb, hid, egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() {
                    // the name rises from the tip's far edge — north of the
                    // colored tongue, not from the page edge — white chalk
                    let font = ink((body * 0.16).clamp(8.5, 13.0));
                    let g = ui.painter().layout_no_wrap(
                        flag.label.trim().to_owned(),
                        font.clone(),
                        crate::theme::NOTE_CHALK,
                    );
                    let h = g.size().x;
                    paint_text_rotated(
                        ui,
                        pos2(xc, edge - tip - 2.0 - h * 0.5),
                        -std::f32::consts::FRAC_PI_2,
                        flag.label.trim(),
                        font,
                        f32::MAX,
                        crate::theme::NOTE_CHALK,
                    );
                }
                // a tip is a call button: touching it opens that page
                if resp.clicked() && inert {
                    self.go_to_page(*sky_page);
                }
            }
        }

        // bodies: this sheet's own tabs; the primary at the address, the
        // rest hugging right
        let mut mine: Vec<Flag> = self
            .flags
            .iter()
            .filter(|f| f.page == page_no)
            .cloned()
            .collect();
        mine.sort_by_key(|f| f.created_at);
        for (k, flag) in mine.iter().enumerate() {
            let xc = page_rect.left()
                + flag_station_x(page_no, count, page_rect.width(), cw, k) * page_rect.width();
            let pivot = pos2(xc, edge);
            // a tab being written on straightens, and its vertical ink makes
            // way for the inline editor's words
            let editing_this = self
                .editing
                .as_ref()
                .map(|e| e.id == flag.id)
                .unwrap_or(false);
            let tilt = if editing_this {
                0.0
            } else {
                (str_hash01(&flag.id) * 2.0 - 1.0) * 0.038
            };
            paint_tab(ui, flag, pivot, cw, body, tip, tilt, false, editing_this, -std::f32::consts::FRAC_PI_2);

            // ---- in-place editing, the same way as marginalia & post-its ----
            if editing_this {
                let editing = self.editing.take().unwrap();
                let fresh = editing.born.elapsed() < std::time::Duration::from_millis(350);
                let edit_rect = Rect::from_min_size(
                    pos2(xc + cw * 0.5 + 6.0, edge + 4.0),
                    vec2(150.0, 26.0),
                );
                // only a ghost outline marks the editing area
                ui.painter().rect_stroke(
                    edit_rect,
                    CornerRadius::same(3),
                    Stroke::new(1.0, Color32::from_white_alpha(45)),
                    egui::StrokeKind::Middle,
                );
                let ink = Color32::from_rgb(64, 66, 72);
                let mut buf = editing.buf.clone();
                let mut layouter =
                    |ui: &Ui, text: &dyn egui::TextBuffer, width: f32| -> std::sync::Arc<egui::Galley> {
                        crate::theme::layout_note(ui, text.as_str(), width, ink)
                    };
                let edit_id = egui::Id::unique(("edit-tab", editing.id.clone()));
                let te = egui::TextEdit::singleline(&mut buf)
                    .desired_width(edit_rect.width())
                    .frame(egui::Frame::NONE)
                    .layouter(&mut layouter)
                    .id(edit_id);
                let resp = ui.put(edit_rect, te);
                ui.memory_mut(|m| m.request_focus(edit_id));
                // tab labels are Latin scratch — drop the platform IME for
                // this editor so keys bypass fcitx5 and its per-keystroke
                // protocol round-trips (note bodies keep the full IME)
                ui.output_mut(|o| o.ime = None);
                ui.painter().text(
                    pos2(edit_rect.left(), edit_rect.bottom() + 12.0),
                    Align2::LEFT_TOP,
                    "Esc or click away to save",
                    FontId::proportional(10.0),
                    Color32::from_rgb(140, 140, 145),
                );
                if editor_should_commit(ui, &resp, edit_rect, fresh) {
                    self.save_flag_label(&flag.id, &buf);
                } else {
                    self.editing = Some(EditingNote::fresh(editing.id, buf));
                }
                continue;
            }

            // hit box: axis-aligned around the tilted tab
            let bb = Rect::from_min_max(
                pos2(xc - cw * 0.5 - 4.0, edge - tip - 4.0),
                pos2(xc + cw * 0.5 + 4.0, edge + body + 4.0),
            );
            let fid = egui::Id::unique(("flag-tab", self.book.id, flag.id.clone()));
            let resp = ui.interact(bb, fid, egui::Sense::click());
            if !inert {
                continue;
            }
            // a blank tab asks to be written on; double-click retypes a
            // named one, exactly like the notes' inline editing
            if resp.double_clicked() {
                self.editing = Some(EditingNote::fresh(flag.id.clone(), flag.label.clone()));
            } else if resp.clicked() && flag.label.trim().is_empty() {
                self.editing = Some(EditingNote::fresh(flag.id.clone(), flag.label.clone()));
            }
            resp.context_menu(|menu| {
                let mut picked: Option<String> = None;
                menu.horizontal(|row| {
                    row.weak("tip:");
                    for (name, rgb) in crate::model::FLAG_COLORS {
                        if row
                            .button(
                                egui::RichText::new("■")
                                    .color(Color32::from_rgb(rgb[0], rgb[1], rgb[2])),
                            )
                            .clicked()
                        {
                            picked = Some(name.to_string());
                        }
                    }
                });
                if let Some(name) = picked {
                    self.set_flag_color(&flag.id, &name);
                    menu.close();
                }
                if menu.button("Rename tab").clicked() {
                    self.editing = Some(EditingNote::fresh(flag.id.clone(), flag.label.clone()));
                    menu.close();
                }
                if menu.button("Delete tab").clicked() {
                    self.delete_flag(&flag.id);
                    menu.close();
                }
            });
        }
    }

    fn set_flag_color(&mut self, id: &str, color: &str) {
        self.last_flag_color = color.to_owned();
        let Some(f) = self.flags.iter_mut().find(|f| f.id == id) else { return };
        f.color = color.to_owned();
        f.updated_at = now_secs();
        let (page, x, label) = (f.page, f.x, f.label.clone());
        crate::store::with_store(&self.store, |s| {
            s.update_flag(id, page, x, color, &label, now_secs())
        })
        .ok();
    }

    fn save_flag_label(&mut self, id: &str, label: &str) {
        let label = label.trim().to_string();
        let Some(f) = self.flags.iter_mut().find(|f| f.id == id) else { return };
        f.label = label.clone();
        f.updated_at = now_secs();
        let (page, x, color) = (f.page, f.x, f.color.clone());
        crate::store::with_store(&self.store, |s| {
            s.update_flag(id, page, x, &color, &label, now_secs())
        })
        .ok();
    }

    fn delete_flag(&mut self, id: &str) {
        crate::store::with_store(&self.store, |s| s.delete_flag(id)).ok();
        self.flags.retain(|f| f.id != id);
        if self.editing.as_ref().map(|e| e.id.as_str()) == Some(id) {
            self.editing = None;
        }
    }

    // ==================================================================
    // Render worker plumbing
    // ==================================================================

    /// Drain finished render results: swap textures in, adopt the book's
    /// metadata (page count, outline, page sizes) the first time it lands,
    /// and surface one error if the book itself won't open.
    // ==================================================================
    // External-page thumbnails
    // ==================================================================

    /// The foreign book behind a link target, resolved once and kept —
    /// None means the target's book left the library: a dead link.
    pub(crate) fn linked_book(&mut self, fp: &str) -> Option<BookMeta> {
        if !self.linked_books.contains_key(fp) {
            let b = crate::store::with_store(&self.store, |s| s.book_by_fingerprint(fp))
                .ok()
                .flatten();
            self.linked_books.insert(fp.to_string(), b);
        }
        self.linked_books.get(fp).cloned().flatten()
    }

    /// The foreign page's thumbnail for the asking — rendered on a
    /// throwaway thread the first time, drawn from the cache after that.
    /// None while it is in flight, failed, or its book is a dead link.
    pub(crate) fn thumb_for(&mut self, fp: &str, page: u32, quality: u32) -> Option<egui::TextureHandle> {
        let key = (fp.to_string(), page, quality);
        if let Some((tex, shown)) = self.thumb_cache.get_mut(&key) {
            *shown = std::time::Instant::now();
            return Some(tex.clone());
        }
        if self.thumb_asked.contains(&key) {
            return None;
        }
        if self.thumb_inflight.len() >= 6 {
            return None;
        }
        let Some(book) = self.linked_book(fp) else { return None };
        self.thumb_asked.insert(key);
        self.thumb_inflight.push(crate::pdf::spawn_thumb_worker(
            std::path::PathBuf::from(book.path.clone()),
            fp.to_string(),
            page,
            quality,
        ));
        None
    }

    /// Hand-retry a thumbnail that failed: forget the ask, start over.
    fn retry_thumb(&mut self, fp: &str, page: u32, quality: u32) {
        let key = (fp.to_string(), page, quality);
        self.thumb_asked.remove(&key);
        self.thumb_failed.remove(&key);
    }

    /// A thumbnail's last try failed? (drives the picker's retry button)
    fn thumb_failed_at(&self, fp: &str, page: u32, quality: u32) -> bool {
        self.thumb_failed
            .contains_key(&(fp.to_string(), page, quality))
    }

    /// Paint a foreign page thumbnail letterboxed upright inside `rect`,
    /// asking for the render if needed. False while it is missing so the
    /// caller decorates the placeholder.
    fn paint_thumb(&mut self, ui: &Ui, fp: &str, page: u32, quality: u32, rect: Rect) -> bool {
        if let Some(tex) = self.thumb_for(fp, page, quality) {
            let ts = tex.size_vec2();
            let s = (rect.width() / ts.x).min(rect.height() / ts.y);
            let draw = Rect::from_center_size(rect.center(), ts * s);
            ui.painter().image(
                tex.id(),
                draw,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            return true;
        }
        ui.painter()
            .rect_filled(rect, 3, Color32::from_rgb(212, 206, 194));
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            format!("p. {page}"),
            FontId::proportional(11.0),
            Color32::from_rgb(122, 116, 106),
        );
        self.thumb_failed_at(fp, page, quality)
    }

    /// Swap finished thumbnail renders into the cache. `cap` sets how many
    /// may live at once: the reader's link furnishing needs few; the
    /// Paranoia wall may hold its whole case at arm's length.
    pub(crate) fn poll_thumbs(&mut self, ctx: &egui::Context, cap: usize) {
        let mut keep = Vec::new();
        let mut answers = Vec::new();
        for rx in self.thumb_inflight.drain(..) {
            match rx.try_recv() {
                Ok(out) => answers.push(out),
                Err(std::sync::mpsc::TryRecvError::Empty) => keep.push(rx),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        self.thumb_inflight = keep;
        let repaint = !answers.is_empty();
        for out in answers {
            let key = (out.fingerprint.clone(), out.page, out.quality);
            match out.img {
                Some(img) => {
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    let tex = ctx.load_texture(
                        format!("marginal-thumb-{}-{}", out.fingerprint, out.page),
                        color,
                        egui::TextureOptions::LINEAR,
                    );
                    self.thumb_cache.insert(key, (tex, std::time::Instant::now()));
                }
                None => {
                    self.thumb_failed.insert(key, std::time::Instant::now());
                }
            }
        }
        // a link-heavy session fills this fast; evict least-recently shown
        while self.thumb_cache.len() > cap {
            let Some(victim) = self
                .thumb_cache
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.thumb_cache.remove(&victim);
            self.thumb_asked.remove(&victim); // free to be asked again
        }
        if repaint {
            ctx.request_repaint();
        }
    }

    // ==================================================================
    // Web images
    // ==================================================================

    /// The texture behind a web link target, for the asking. The store's
    /// cache answers without any network — a picture fetched once is
    /// immortal. An address never seen goes down a throwaway thread
    /// (its answer landing in `poll_webimages` like a pdfium render); a
    /// page's address fished differently: text first, card image after.
    /// None while it is in flight, failed, or not a real web address.
    fn webimage_for(
        &mut self,
        ctx: &egui::Context,
        url: &str,
        pull: WebPull,
    ) -> Option<egui::TextureHandle> {
        if crate::webimage::normalize(url).is_none() {
            return None;
        }
        let hash = crate::webimage::url_hash(url);
        if let Some((tex, shown)) = self.image_cache.get_mut(&hash) {
            *shown = std::time::Instant::now();
            return Some(tex.clone());
        }
        if self.image_failed.contains_key(&hash)
            || self.image_asked.contains(&hash)
            || self.image_inflight.len() >= 4
        {
            return None;
        }
        // the store remembers: decode straight from its cache, no network
        let cached = crate::store::with_store(&self.store, |s| s.cached_web_image(&hash))
            .ok()
            .flatten();
        if let Some(hit) = cached {
            return self.decode_webimage(&hash, &hit.bytes, ctx, pull);
        }
        // down the wire: the answer rides a one-shot channel
        let for_tx = url.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        match pull {
            WebPull::Image => {
                crate::webimage::fetch(url, move |res| {
                    let _ = tx.send((for_tx, pull, res));
                });
            }
            WebPull::Page => {
                crate::webimage::fetch_page_card(url, move |res| {
                    let _ = tx.send((for_tx, pull, res));
                });
            }
        }
        self.image_asked.insert(hash);
        self.image_inflight.push(rx);
        None
    }

    /// The texture for a page note — its card picture, or the generic
    /// uniform the moment the site declines (no og:image, dead address,
    /// still in flight): a desk card never shows a hole for a page.
    fn webpage_tex(&mut self, ctx: &egui::Context, url: &str) -> egui::TextureHandle {
        match self.webimage_for(ctx, url, WebPull::Page) {
            Some(tex) => tex,
            None => self.generic_page_tex(ctx),
        }
    }

    /// The generic uniform: 16:9, the desk's own materials — charcoal
    /// paper, its dot grid, an empty frame. Painted, never stored: it is
    /// nobody's content.
    fn generic_page_tex(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        let key = "generic-16x9";
        if let Some((tex, shown)) = self.image_cache.get_mut(key) {
            *shown = std::time::Instant::now();
            return tex.clone();
        }
        let (w, h) = (800u32, 450u32);
        let (base, ink, edge) = ([46u8, 44, 42], [70u8, 67, 64], [64u8, 61, 58]);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0u32..h {
            for x in 0u32..w {
                let i = ((y * w + x) * 4) as usize;
                let [mut r, mut g, mut b] = base;
                // the dot grid, intersections every 24px
                let (dx, dy) = (x % 24, y % 24);
                if (dx as i32 - 12).abs() <= 1 && (dy as i32 - 12).abs() <= 1 {
                    [r, g, b] = ink;
                }
                // an empty frame, inset and 3px wide
                let (fl, fr, ft, fb) = (60, w - 60, 52, h - 52);
                if x >= fl && x < fr && y >= ft && y < fb
                    && (x < fl + 3 || x >= fr - 3 || y < ft + 3 || y >= fb - 3)
                {
                    [r, g, b] = edge;
                }
                // the emblem: an empty circle and its small heart
                let cx = x as f32 - w as f32 / 2.0;
                let cy = y as f32 - h as f32 / 2.0;
                let d = (cx * cx + cy * cy).sqrt();
                if (d > 68.0 && d < 73.0) || d < 7.0 {
                    [r, g, b] = ink;
                }
                px[i] = r;
                px[i + 1] = g;
                px[i + 2] = b;
                px[i + 3] = 255;
            }
        }
        let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px);
        let tex = ctx.load_texture(key, color, egui::TextureOptions::LINEAR);
        self.image_cache
            .insert(key.to_string(), (tex.clone(), std::time::Instant::now()));
        tex
    }

    /// Cached bytes → texture, recorded in the map. Very large pictures
    /// shrink before they paint; the bytes in the store stay original. A
    /// page's picture is composed onto an exact 16:9 mat, so the desk
    /// card keeps the site-photo shape whatever aspect the card had.
    fn decode_webimage(
        &mut self,
        hash: &str,
        bytes: &[u8],
        ctx: &egui::Context,
        pull: WebPull,
    ) -> Option<egui::TextureHandle> {
        let (w, h, mut rgba) = crate::webimage::to_rgba(bytes).ok()?;
        let (mut w, mut h) = (w as u32, h as u32);
        const MAX_DIM: u32 = 2400;
        if w.max(h) > MAX_DIM {
            let s = MAX_DIM as f32 / w.max(h) as f32;
            let nw = (w as f32 * s).max(1.0) as u32;
            let nh = (h as f32 * s).max(1.0) as u32;
            let img = image::RgbaImage::from_raw(w, h, rgba.clone())?;
            let small = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
            rgba = small.into_raw();
            (w, h) = (nw, nh);
        }
        if pull == WebPull::Page {
            // the site-photo mat: charcoal bars carry the difference
            // between the card's own aspect and the page note's 16:9
            let (cw, ch) = (800u32, 450u32);
            let src = image::RgbaImage::from_raw(w, h, rgba.clone())?;
            let scale = (cw as f32 / w as f32).min(ch as f32 / h as f32);
            let dw = ((w as f32 * scale) as u32).max(1).min(cw);
            let dh = ((h as f32 * scale) as u32).max(1).min(ch);
            let small = if (dw, dh) != (w, h) {
                image::imageops::resize(&src, dw, dh, image::imageops::FilterType::Triangle)
            } else {
                src
            };
            let mut mat = image::RgbaImage::from_pixel(cw, ch, image::Rgba([53, 51, 48, 255]));
            image::imageops::overlay(
                &mut mat,
                &small,
                ((cw - dw) / 2) as i64,
                ((ch - dh) / 2) as i64,
            );
            rgba = mat.into_raw();
            (w, h) = (cw, ch);
        }
        let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        let tex = ctx.load_texture(
            format!("marginal-image-{hash}"),
            color,
            egui::TextureOptions::LINEAR,
        );
        self.image_cache
            .insert(hash.to_string(), (tex.clone(), std::time::Instant::now()));
        Some(tex)
    }

    /// Hand-retry a web image that failed (the ↻ on its placeholder).
    fn retry_webimage(&mut self, url: &str) {
        let hash = crate::webimage::url_hash(url);
        self.image_asked.remove(&hash);
        self.image_failed.remove(&hash);
    }

    /// Refetch on purpose: forget the cached paint too, so the next ask
    /// really goes down the wire again (the store's bytes are replaced
    /// when the new answer lands).
    fn refresh_webimage(&mut self, url: &str) {
        self.retry_webimage(url);
        self.image_cache
            .remove(&crate::webimage::url_hash(url));
    }

    /// A web image's last fetch failed? (drives the picker's retry button
    /// and the dead-link red on caption strips)
    fn webimage_failed_at(&self, url: &str) -> bool {
        self.image_failed
            .contains_key(&crate::webimage::url_hash(url))
    }

    /// Swap finished web-image fetches into the cache: bytes go to the
    /// store (the never-fetched-again memory), pixels to the texture map.
    fn poll_webimages(&mut self, ctx: &egui::Context) {
        let mut keep = Vec::new();
        let mut answers = Vec::new();
        for rx in self.image_inflight.drain(..) {
            match rx.try_recv() {
                Ok(out) => answers.push(out),
                Err(std::sync::mpsc::TryRecvError::Empty) => keep.push(rx),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
            }
        }
        self.image_inflight = keep;
        let mut repaint = false;
        for (url, pull, res) in answers {
            let hash = crate::webimage::url_hash(&url);
            self.image_asked.remove(&hash); // the ask is over either way
            match res {
                Ok(f) => {
                    let _ = crate::store::with_store(&self.store, |s| {
                        s.set_web_image(&url, &hash, &f.bytes, &f.kind, now_secs())
                    });
                    self.decode_webimage(&hash, &f.bytes, ctx, pull);
                    self.image_failed.remove(&hash);
                    repaint = true;
                }
                Err(_) => {
                    self.image_failed.insert(hash, std::time::Instant::now());
                }
            }
        }
        // pictures arrive big; keep only the freshest paints around
        while self.image_cache.len() > 16 {
            let Some(victim) = self
                .image_cache
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.image_cache.remove(&victim);
        }
        if repaint {
            ctx.request_repaint();
        }
    }

    fn poll_renders(&mut self, ctx: &egui::Context) {
        // drain first so note-birth (which touches &mut self) can't race
        // the channel borrow
        let results: Vec<RenderResult> = {
            let Some(rx) = &self.render_rx else { return };
            let mut out = Vec::new();
            loop {
                match rx.try_recv() {
                    Ok(r) => out.push(r),
                    Err(_) => break,
                }
            }
            out
        };
        let repaint = !results.is_empty();
        for result in results {
            // Meta is the worker's hello, not an answer to a job; every job
            // answer frees the pipe for the next wish
            if !matches!(result, RenderResult::Meta(_)) {
                self.render_sent = self.render_sent.saturating_sub(1);
            }
            match result {
                RenderResult::Meta(meta) => {
                    self.page_count = meta.page_count.max(1);
                    // the file may differ from the scan (replaced, shrunk):
                    // never sit past its end
                    if self.page > self.page_count {
                        self.page = self.page_count;
                    }
                    self.chapter_marks = meta.outline.clone();
                    self.doc_info = Some(meta);
                    crate::store::with_store(&self.store, |s| {
                        s.set_page_count(self.book.id, self.page_count)
                    })
                    .ok();
                }
                RenderResult::Image { page, quality, img } => {
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    let tex = ctx.load_texture(
                        format!("marginal-page-{}-{}", self.book.id, page),
                        color,
                        egui::TextureOptions::LINEAR,
                    );
                    self.page_tex_cache.insert(
                        page,
                        PageTex {
                            tex,
                            quality,
                            last_used: std::time::Instant::now(),
                        },
                    );
                    // a success clears the failure memory: the next failure
                    // starts the backoff ladder from 4s again
                    self.render_failed.remove(&page);
                    // the wish is answered: the loading ring goes away
                    self.render_asked.remove(&page);
                    // Evict the least-recently-*shown* page: the desk touches
                    // every visible sheet each frame, so a page on screen can
                    // never be the victim. The old pick — the first key in the
                    // map's internal order — was arbitrary and could evict one
                    // of the two sheets in view, which then fell back to the
                    // blank placeholder while re-rendering: the ping-pong that
                    // read as flicker.
                    while self.page_tex_cache.len() > 6 {
                        let Some(victim) = self
                            .page_tex_cache
                            .iter()
                            .min_by_key(|(_, t)| t.last_used)
                            .map(|(k, _)| *k)
                        else { break };
                        self.page_tex_cache.remove(&victim);
                    }
                }
                RenderResult::Failed { page, open_failed } => {
                    // mark the page failed — open failures take the same
                    // gentle retry ladder as render failures, so a missing
                    // or not-yet-finished-copy file pace its re-attempts
                    // instead of being hammered every frame
                    let now = std::time::Instant::now();
                    self.render_asked.remove(&page); // no wish out → no ring
                    match self.render_failed.entry(page) {
                        std::collections::hash_map::Entry::Occupied(mut e) => {
                            let f = e.get_mut();
                            f.at = now;
                            f.n += 1;
                        }
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(FailedRender { at: now, n: 0 });
                        }
                    }
                    if self.error.is_none() {
                        self.error = Some(if open_failed {
                            "could not open the book file".into()
                        } else {
                            format!("could not render page {page}")
                        });
                    }
                }
                RenderResult::PageText { page, lines } => {
                    self.text_pending.remove(&page);
                    self.page_lines.insert(page, lines);
                }
                RenderResult::Mapped { page, rect, span } => {
                    // the marker is consumed either way — refusal by page
                    // state below decides, so a refused answer can never
                    // linger as an old wish to be answered again later
                    if self.map_pending == Some((page, rect)) {
                        self.map_pending = None;
                    }
                    // stale answers (a superseded selection) are refused;
                    // so are answers to a sweep whose ends a handle drag
                    // has already taken over — the drag sends Span jobs
                    if self.selection.as_ref().map(|(p, _)| *p) != Some(page)
                        || self.span_drag.as_ref().map(|d| d.page()) == Some(page)
                    {
                        continue;
                    }
                    if self.selection.as_ref().map(|(p, _)| *p) == Some(page) {
                        self.mapped = span.map(|s| (page, s));
                        // an arm button clicked while the words were still
                        // being found — birth the note now (or, for a link,
                        // open the picker with the words riding along)
                        if let Some(mode) = self.await_arm.take() {
                            if let Some((_, sp)) = self.mapped.take() {
                                if mode == ArmMode::Link {
                                    self.open_link_picker(
                                        Some((page, sp)),
                                        None,
                                        None,
                                        PickArm::Page,
                                    );
                                } else if mode == ArmMode::WebImage {
                                    self.open_link_picker(
                                        Some((page, sp)),
                                        None,
                                        None,
                                        PickArm::Image,
                                    );
                                } else if mode == ArmMode::WebPage {
                                    self.open_link_picker(
                                        Some((page, sp)),
                                        None,
                                        None,
                                        PickArm::WebPage,
                                    );
                                } else {
                                    self.create_text_note(mode, page, sp);
                                }
                            }
                        }
                    }
                }
                RenderResult::SpanMapped { page, req, span } => {
                    self.apply_span_answer(page, req, span);
                }
            }
        }
        // a drained pipe always wants the next wish queued — fresh
        // requests during the drain pump themselves already
        self.pump_renders();
        if repaint {
            ctx.request_repaint();
        }
    }

    /// Ask the worker for `page` at `quality`. The wish joins the UI-side
    /// queue (deduped per page: a lower quality never downgrades a queued
    /// one) and the queue pumps one job at a time into the serial worker.
    /// A failed page is only wished again after its quiet window
    /// (retry_backoff, growing with the page's consecutive failures).
    fn request_render(&mut self, page: u32, quality: u32) {
        if let Some(f) = self.render_failed.get(&page) {
            if std::time::Instant::now().duration_since(f.at) < retry_backoff(f.n) {
                return; // inside the quiet window
            }
            // the window has passed: forget the failure so the job
            // goes out — another failure re-enters the map with n + 1
            self.render_failed.remove(&page);
        }
        merge_wish(&mut self.render_waiting, page, quality);
        // the ring on the placeholder runs from the first ask, not from
        // the send — a queued-but-unpumped wish is still "coming"
        self.render_asked
            .entry(page)
            .or_insert_with(std::time::Instant::now);
        self.pump_renders();
    }

    /// Hand the worker at most one job: it rasterizes strictly serially
    /// (a global pdfium mutex), so each answer — not the mpsc FIFO —
    /// decides what's next. Priority: the sheets on screen first. Wishes
    /// for pages flipped past survive in the queue and run when nothing
    /// visible wants work; nothing visible ever queues behind them.
    fn pump_renders(&mut self) {
        if self.render_sent > 0 {
            return; // the worker is busy; the next answer pumps again
        }
        let visible = self.visible_pages();
        let Some(idx) = next_waiting_index(&self.render_waiting, &visible) else {
            return;
        };
        let (page, quality) = self.render_waiting.remove(idx);
        if let Some(tx) = &self.render_tx {
            let _ = tx.send(RenderJob::Page { page, quality });
            self.render_sent += 1;
        }
    }

    /// The pages whose sheets the desk draws right now.
    fn visible_pages(&self) -> Vec<u32> {
        let (left, right) = self.spread_pair();
        let mut visible = Vec::new();
        if let Some(l) = left {
            visible.push(l);
        }
        if let Some(r) = right {
            visible.push(r);
        }
        visible
    }

    // ==================================================================
    // Text selection → text-anchored notes
    // ==================================================================

    /// Pull a page's text layer (line boxes) the first time the pointer
    /// can select on it. Scans without text answer empty and simply
    /// never offer selection — those pages keep click-to-place.
    fn request_text(&mut self, page: u32) {
        if self.page_lines.contains_key(&page) || !self.text_pending.insert(page) {
            return;
        }
        if let Some(tx) = &self.render_tx {
            let _ = tx.send(RenderJob::Text { page });
        } else {
            self.text_pending.remove(&page);
        }
    }

    /// Refine a finished selection into exact words: the desk clips each
    /// touched line to the sweep, the worker maps every patch to its
    /// boundary characters and re-partitions the range.
    fn request_map(&mut self, page: u32, rect: [f32; 4]) {
        let patches = self
            .page_lines
            .get(&page)
            .map(|lines| selection_patches(lines, rect));
        if let (Some(tx), Some(patches)) = (&self.render_tx, patches) {
            let _ = tx.send(RenderJob::Map { page, rect, patches });
            self.map_pending = Some((page, rect));
        } else {
            self.map_pending = None; // no text layer: the selection stays raw
        }
    }

    // ----------------------------------------------------------------
    // Selection handles: mobile-style droplets at a passage's ends
    // ----------------------------------------------------------------

    /// What the handles show on this page: creation first — the standing
    /// selection's mapped ends carry their droplets always, so nudging
    /// costs nothing extra — else a stored text note whose words the
    /// pointer rides. `Reveal.grab` says what a grab would begin.
    fn handle_reveal(
        &self,
        page_no: u32,
        page_anns: &[Annotation],
        page_rect: Rect,
        pointer: Option<Pos2>,
        allow: bool,
    ) -> Option<Reveal> {
        if !allow {
            return None;
        }
        let np = pointer.map(|p| norm_page_pt(p, page_rect));

        // creation first: the fresh selection's ends are on offer until
        // its note is born, hovered or not
        let standing = self
            .selection
            .as_ref()
            .filter(|(p, _)| *p == page_no)
            .and_then(|_| self.mapped.as_ref().filter(|(p, _)| *p == page_no));
        if let Some((_, span)) = standing {
            let mut rv = Reveal {
                display: crate::model::TextSpan {
                    start: span.start,
                    end: span.end,
                    lines: span.lines.clone(),
                    quote: span.quote.clone(),
                },
                grab: None,
                dragging: None,
                note_mark: false,
            };
            match &self.span_drag {
                Some(SpanDrag::Create { page, front, pointer, .. }) if *page == page_no => {
                    rv.dragging = Some((*front, *pointer));
                }
                _ => {
                    rv.grab = np
                        .and_then(|p| droplet_grab_from(&span.lines, page_rect, p))
                        .map(|front| (Grab::Create, front));
                }
            }
            return Some(rv);
        }
        if self.select_drag.as_ref().map(|(p, _)| *p) == Some(page_no) {
            return None; // a sweep is finding its own words
        }
        // stored text notes: the mark and its handles appear while the
        // pointer rides the passage — or one of its ends is mid-drag
        for ann in page_anns {
            let stored = match &ann.anchor {
                Anchor::TextPin { span, .. }
                | Anchor::TextMargin { span, .. }
                | Anchor::ExtTextPin { span, .. } => span,
                _ => continue,
            };
            if let Some(SpanDrag::Note { id, page, front, pointer, preview, .. }) = &self.span_drag
            {
                if *page == page_no && id == &ann.id {
                    return Some(Reveal {
                        display: preview.clone(),
                        grab: None,
                        dragging: Some((*front, *pointer)),
                        note_mark: !matches!(ann.anchor, Anchor::TextMargin { .. }),
                    });
                }
            }
            let Some(p) = np else { continue };
            if self.editing.as_ref().map(|e| e.id == ann.id).unwrap_or(false) {
                continue; // the note is being typed; its ghost is up
            }
            // the pointer rides the passage's block (a hair of grace), or
            // one of its floating handles — the bulbs reach above the block
            let u = stored.union();
            let (pad_x, pad_y) =
                (5.0 / page_rect.width().max(1.0), 5.0 / page_rect.height().max(1.0));
            let inside = u[0] - pad_x <= p[0]
                && p[0] <= u[2] + pad_x
                && u[1] - pad_y <= p[1]
                && p[1] <= u[3] + pad_y;
            let near = droplet_grab_from(&stored.lines, page_rect, p).is_some();
            if !inside && !near {
                continue;
            }
            let grab =
                droplet_grab_from(&stored.lines, page_rect, p).map(|front| {
                    (Grab::Note { id: ann.id.clone(), orig: stored.clone() }, front)
                });
            return Some(Reveal {
                display: stored.clone(),
                grab,
                dragging: None,
                note_mark: !matches!(ann.anchor, Anchor::TextMargin { .. }),
            });
        }
        None
    }

    /// The span a stored text note shows right now: its mid-drag preview
    /// while an end is being pulled — the derived pin, the snapped dot and
    /// the desk mark all ride along — else the stored words.
    fn note_span_preview(&self, id: &str) -> Option<crate::model::TextSpan> {
        match &self.span_drag {
            Some(SpanDrag::Note { id: did, preview, .. }) if did == id => Some(preview.clone()),
            _ => None,
        }
    }

    /// A droplet has seized the pointer: the drag begins. Creation pulls
    /// the standing selection's ends; a stored note opens a preview of
    /// its stored span — the store is touched only when the handle drops.
    fn begin_span_drag(
        &mut self,
        page_no: u32,
        grab: Grab,
        front: bool,
        p: Option<Pos2>,
        page_rect: Rect,
    ) {
        let pos = p.map(|p| norm_page_pt(p, page_rect)).unwrap_or([0.5, 0.5]);
        self.span_drag = Some(match grab {
            Grab::Create => SpanDrag::Create {
                page: page_no,
                front,
                pointer: pos,
                sent: [f32::MIN_POSITIVE, f32::MIN_POSITIVE],
            },
            Grab::Note { id, orig } => SpanDrag::Note {
                page: page_no,
                id,
                orig: orig.clone(),
                preview: orig,
                front,
                pointer: pos,
                sent: [f32::MIN_POSITIVE, f32::MIN_POSITIVE],
            },
        });
    }

    /// Dispatch a handle-drag refinement: the dragged handle's pointer
    /// position asks for the nearest character boundary against the
    /// standing range. Only real travel goes out — a droplet riding
    /// still pixels is no question worth asking — and answers refuse any
    /// but the newest request number.
    fn request_span(&mut self, page: u32, pos: [f32; 2], front: bool, first: u32, last: u32) {
        if let Some(d) = self.span_drag.as_mut() {
            d.set_pointer(pos);
        }
        let moved = match self.span_drag.as_ref() {
            Some(d) => {
                let s = d.sent();
                (s[0] - pos[0]).abs() + (s[1] - pos[1]).abs() > 0.0015
            }
            None => return,
        };
        if !moved {
            return;
        }
        self.span_req += 1;
        if let Some(tx) = &self.render_tx {
            let _ = tx.send(RenderJob::Span {
                page,
                req: self.span_req,
                pos,
                front,
                first,
                last,
            });
        }
        if let Some(d) = self.span_drag.as_mut() {
            d.set_sent(pos);
        }
    }

    /// A handle-drag answer lands: only the newest request counts, the
    /// drag must still live, and a creation drag needs its selection
    /// standing (an arm may have snatched the words mid-flight).
    fn apply_span_answer(&mut self, page: u32, req: u64, span: Option<MappedSpan>) {
        if self.span_req != req || self.span_drag.is_none() {
            return; // a lagging pointer frame; the drag may have ended
        }
        let Some(sp) = span else { return };
        match self.span_drag.as_mut() {
            Some(SpanDrag::Create { .. }) => {
                if self.selection.as_ref().map(|(p, _)| *p) == Some(page) {
                    // the standing selection keeps its raw box; only the
                    // words underneath are re-chosen
                    self.mapped = Some((page, sp));
                }
            }
            Some(SpanDrag::Note { preview, .. }) => {
                // the preview evolves while the store sleeps
                *preview = crate::model::TextSpan {
                    start: sp.start,
                    end: sp.end,
                    lines: sp.lines,
                    quote: sp.quote,
                };
            }
            None => {}
        }
    }

    /// A stored note's pulled ends, committed on release: the span's
    /// words, line rects and quote are rewritten, and everything
    /// downstream — the desk mark, the strip's typewriter slip, a
    /// marginalia dot re-snapped to the passage's last line — derives
    /// from the stored span by itself.
    fn commit_note_span(
        &mut self,
        id: &str,
        orig: &crate::model::TextSpan,
        preview: &crate::model::TextSpan,
    ) {
        if preview == orig {
            return; // the nudge returned home: nothing to write
        }
        let Some(mut ann) = self.fetch_annotation(id) else { return };
        ann.updated_at = now_secs();
        match &mut ann.anchor {
            Anchor::TextPin { span, .. }
            | Anchor::TextMargin { span, .. }
            | Anchor::ExtTextPin { span, .. } => *span = preview.clone(),
            _ => return,
        }
        self.save_annotation(ann);
    }

    /// A note born from words. The selection's page wins — in book view
    /// a passage on the left sheet must stick to that sheet even when
    /// the spread anchor sits elsewhere.
    fn create_text_note(&mut self, mode: ArmMode, page: u32, mapped: crate::pdf::MappedSpan) {
        let span = crate::model::TextSpan {
            start: mapped.start,
            end: mapped.end,
            lines: mapped.lines,
            quote: mapped.quote,
        };
        let anchor = match mode {
            ArmMode::PostIt => Anchor::TextPin {
                span,
                card: None,
                card_s: None,
                size: None,
            },
            ArmMode::Margin => Anchor::TextMargin { span },
            // tabs don't take text — a tab hangs at a page's address
            ArmMode::Flag => return,
            // links born from words never reach this: the arm hands the
            // words to the target picker, which births the note itself
            ArmMode::Link | ArmMode::WebImage | ArmMode::WebPage => return,
        };
        self.spawn_annotation(page, anchor);
        let _ = self.selection.take();
        let _ = self.mapped.take();
        self.await_arm = None;
    }

    /// Insert, remember, and open for typing — shared by click-to-place
    /// and born-from-words notes.
    fn spawn_annotation(&mut self, page: u32, anchor: Anchor) {
        let now = now_secs();
        let color = match anchor {
            Anchor::PostIt { .. } | Anchor::TextPin { .. } => "yellow",
            Anchor::ExtPostIt { .. } | Anchor::ExtTextPin { .. } => "blue",
            _ => "blue",
        };
        let ann = Annotation {
            id: uuid::Uuid::new_v4().to_string(),
            page,
            anchor,
            body: String::new(),
            color: color.into(),
            created_at: now,
            updated_at: now,
        };
        crate::store::with_store(&self.store, |s| s.insert_annotation(self.book.id, &ann)).ok();
        self.annotations.push(ann.clone());
        // strictly on birth: if the strip is open it asks to center on the
        // newcomer (a note, a marginalium or a link note alike)
        if self.show_notes_panel {
            self.strip_focus = Some(ann.id.clone());
            self.scroll_trace(format!("birth: wish set id={} page={}", ann.id, page));
        }
        self.armed = None;
        self.editing = Some(EditingNote::fresh(ann.id, String::new()));
    }

    /// The one 📌/🗒 arm rule: with a finished selection the note is born
    /// from the words — at once if the precise mapping landed, else the
    /// arm is claimed and fulfilled on arrival. Without a selection the
    /// old arm-and-click-to-place flow stands.
    fn arm_or_text_note(&mut self, mode: ArmMode) {
        if let Some((page, _)) = self.selection.clone() {
            match (self.mapped.take(), self.await_arm.take()) {
                (Some((p, span)), _) if p == page => self.create_text_note(mode, page, span),
                _ => {
                    self.await_arm = Some(mode);
                }
            }
            return;
        }
        self.armed = if self.armed == Some(mode) {
            None
        } else {
            Some(mode)
        };
    }

    /// The 🔗 arm: exactly the 📌 rule while words are held, except the
    /// birth opens the target picker instead of creating the note — the
    /// words ride along. With no words, arm for click-to-place. Clicking
    /// it again while the picker is open closes the picker.
    fn arm_or_link(&mut self) {
        if self.link_pick.take().is_some() {
            return;
        }
        if let Some((page, _)) = self.selection.clone() {
            match (self.mapped.take(), self.await_arm.take()) {
                (Some((p, span)), _) if p == page => {
                    self.open_link_picker(Some((page, span)), None, None, PickArm::Page);
                }
                _ => {
                    self.await_arm = Some(ArmMode::Link);
                }
            }
            return;
        }
        self.armed = if self.armed == Some(ArmMode::Link) {
            None
        } else {
            Some(ArmMode::Link)
        };
    }

    /// Open the target picker — for a fresh link (held words or an armed
    /// spot), or to re-target an existing note (edit mode preloads the
    /// current target: its book and page, or its address on the right arm).
    fn open_link_picker(
        &mut self,
        span: Option<(u32, crate::pdf::MappedSpan)>,
        pin: Option<[f32; 2]>,
        edit: Option<AnnotationId>,
        arm: PickArm,
    ) {
        self.armed = None;
        let all_books = crate::store::with_store(&self.store, |s| s.books()).unwrap_or_default();
        let (mut book, mut page, mut url, mut is_arm) = (None, 1u32, String::new(), arm);
        if let Some(id) = &edit {
            if let Some(a) = self.fetch_annotation(id) {
                match a.anchor.ext_target().cloned() {
                    Some(LinkTarget::Page { book: fp, page: p }) => {
                        book = crate::store::with_store(&self.store, |s| s.book_by_fingerprint(&fp))
                            .ok()
                            .flatten();
                        page = p;
                    }
                    Some(LinkTarget::Image { url: u }) => {
                        is_arm = PickArm::Image;
                        url = u;
                    }
                    Some(LinkTarget::WebPage { url: u }) => {
                        is_arm = PickArm::WebPage;
                        url = u;
                    }
                    _ => {}
                }
            }
        }
        self.link_pick = Some(LinkPick {
            edit,
            span,
            pin,
            arm: is_arm,
            url,
            all_books,
            book,
            page,
            search: String::new(),
            preview_asked: None,
            web_asked: None,
        });
    }

    /// The 🌐 arm: the same rules as the 🔗 arm, but the picker opens
    /// straight on the paste-an-image arm. With no words, arm for
    /// click-to-place — the pin lands where the page is clicked.
    fn arm_or_web(&mut self) {
        self.arm_or_web_pick(PickArm::Image);
    }

    /// The 📰 arm: the same birth again, straight on the paste-a-page arm.
    fn arm_or_webpage(&mut self) {
        self.arm_or_web_pick(PickArm::WebPage);
    }

    /// The shared body of both web arms (whichever arm stands open, the
    /// words ride along or the pin waits for the page click).
    fn arm_or_web_pick(&mut self, arm: PickArm) {
        if self.link_pick.take().is_some() {
            return;
        }
        let mode = match arm {
            PickArm::Page => ArmMode::Link,
            PickArm::Image => ArmMode::WebImage,
            PickArm::WebPage => ArmMode::WebPage,
        };
        if let Some((page, _)) = self.selection.clone() {
            match (self.mapped.take(), self.await_arm.take()) {
                (Some((p, span)), _) if p == page => {
                    self.open_link_picker(Some((page, span)), None, None, arm);
                }
                _ => {
                    self.await_arm = Some(mode);
                }
            }
            return;
        }
        self.armed = if self.armed == Some(mode) {
            None
        } else {
            Some(mode)
        };
    }

    /// Birth the link note once a target was picked: text-linked notes
    /// keep their words (pin at the span's middle, not draggable), point-
    /// linked notes keep the armed spot. The caption editor opens at once.
    fn create_ext_note(&mut self, target: LinkTarget) {
        let Some(pick) = self.link_pick.take() else { return };
        if let Some((page, mapped)) = pick.span {
            let span = crate::model::TextSpan {
                start: mapped.start,
                end: mapped.end,
                lines: mapped.lines,
                quote: mapped.quote,
            };
            let anchor = Anchor::ExtTextPin {
                target,
                span,
                card: None,
                card_s: None,
                size: None,
            };
            self.spawn_annotation(page, anchor);
        } else if let Some([nx, ny]) = pick.pin {
            let anchor = Anchor::ExtPostIt {
                target,
                x: nx,
                y: ny,
                card: None,
                card_s: None,
                size: None,
            };
            self.spawn_annotation(self.page, anchor);
        }
        self.refresh_incoming();
    }

    /// Point an existing link note at another page: the anchor's geometry
    /// and words stay, only the destination changes.
    fn retune_ext_note(&mut self, target: LinkTarget) {
        let Some(pick) = self.link_pick.take() else { return };
        let Some(id) = pick.edit else { return };
        if let Some(mut a) = self.fetch_annotation(&id) {
            match &mut a.anchor {
                Anchor::ExtPostIt { target: t, .. } | Anchor::ExtTextPin { target: t, .. } => {
                    *t = target
                }
                _ => return,
            }
            a.updated_at = now_secs();
            self.save_annotation(a);
        }
        self.refresh_incoming();
    }

    // ==================================================================
    // Post-its
    // ==================================================================

    /// A post-it = a red pin on the page + a paper card hanging on the desk,
    /// joined by a faint dashed thread. Analog paper: hand-tilted silhouette,
    /// dog-ear curl, layered shadow, grain, elastic ink-height, resize grip.
    fn draw_postit(
        &mut self,
        ui: &mut Ui,
        ann: &Annotation,
        page_rect: Rect,
        auto: Option<[f32; 2]>,
        bars: &mut Vec<(Annotation, Rect)>,
    ) {
        // where the pin sits: a geometric note keeps its stored spot; a
        // note born from words derives it from the middle of the passage
        // — and that pin is semantic, so it cannot be dragged. Link notes
        // follow their cousins exactly, words or point.
        let preview = self.note_span_preview(&ann.id);
        let (pin_xy, card, card_s, size_stored, pin_movable) = match ann.anchor {
            Anchor::PostIt {
                x,
                y,
                card,
                card_s,
                size,
            } => ([x, y], card, card_s, size, true),
            Anchor::TextPin {
                ref span,
                card,
                card_s,
                size,
            } => {
                // a mid-drag span moves the derived pin ahead of the store
                let sp = preview.as_ref().unwrap_or(span);
                (sp.pin(), card, card_s, size, false)
            }
            Anchor::ExtPostIt {
                x,
                y,
                card,
                card_s,
                size,
                ..
            } => ([x, y], card, card_s, size, true),
            Anchor::ExtTextPin {
                ref span,
                card,
                card_s,
                size,
                ..
            } => {
                let sp = preview.as_ref().unwrap_or(span);
                (sp.pin(), card, card_s, size, false)
            }
            _ => return,
        };
        // a link note's card is furniture for its destination: thumbnail
        // + label + caption, and clicking it jumps to the target page.
        // Its furniture swaps red pin for a cold steel clip.
        let ext_target = ann.anchor.ext_target().cloned();
        let is_ext = ext_target.is_some();
        let mut ext_fp_page: Option<(String, u32)> = None;
        if let Some(LinkTarget::Page { book, page }) = &ext_target {
            ext_fp_page = Some((book.clone(), *page));
        }
        let mut ext_title: Option<String> = None;
        if let Some((fp, _)) = &ext_fp_page {
            ext_title = self.linked_book(fp).map(|b| b.title);
        }
        // per-view-mode slot: user-set position wins, else auto-hug the pin
        let user_slot = if self.facing { card_s } else { card };
        let [cx, cy] = user_slot.or(auto).unwrap_or([0.4, 0.0]);

        // ---- size: user choice, floor = pad minimum, ceiling = the ink ----
        let [min_w, min_h] = self.card_min_size(ui);
        let pad = crate::theme::NOTE_PAD;
        let [mut w, mut h] = size_stored.unwrap_or([min_w, min_h]);
        if w < 1.0 {
            w = min_w;
        }
        if h < 1.0 {
            h = min_h;
        }
        w = w.max(min_w);
        h = h.max(min_h);
        // a link card must fit its thumbnail with room to spare
        if ext_fp_page.is_some() {
            w = w.max(172.0);
        }
        let text_w = w - 2.0 * pad;

        // a link card's fixed furniture above the caption: the label line
        // naming the destination, then the target's page thumbnail
        let label_text: Option<String> = ext_target.as_ref().map(|t| match t {
            LinkTarget::Page { page, .. } => format!(
                "→ {} · p. {}",
                ext_title.clone().unwrap_or_else(|| "missing book".into()),
                page
            ),
            other => crate::links::describe(other),
        });
        let thumb_rect_h = if ext_fp_page.is_some() {
            ((w - 2.0 * pad) * 1.30).min(300.0)
        } else {
            0.0
        };
        let link_h = if ext_fp_page.is_some() {
            15.0 + 3.0 + thumb_rect_h + 7.0
        } else {
            0.0
        };

        let pin_pos = pos2(
            page_rect.min.x + pin_xy[0] * page_rect.width(),
            page_rect.min.y + pin_xy[1] * page_rect.height(),
        );

        // ---- effective height: ink + padding (ann body, or live buffer) ----
        let ink_height = |s: &str| -> f32 {
            if s.trim().is_empty() {
                0.0
            } else {
                crate::theme::layout_note(ui, s, text_w, Color32::TRANSPARENT).size().y
                    + 2.0 * pad
            }
        };
        let mut h_eff = h.max(min_h).max(ink_height(&ann.body).ceil() + link_h);

        let card_top = pos2(
            page_rect.min.x + cx * page_rect.width(),
            page_rect.min.y + cy * page_rect.height(),
        );
        let mut card = Rect::from_min_size(card_top, vec2(w, h_eff));

        // ---- if editing, the live buffer drives growth ----
        let editing_this = self.editing.as_ref().map(|e| e.id == ann.id).unwrap_or(false);
        let mut editing_fresh = false;
        let editing = if editing_this {
            let e = self.editing.take().unwrap();
            editing_fresh = e.born.elapsed() < std::time::Duration::from_millis(350);
            let g = crate::theme::layout_note(ui, e.buf.as_str(), text_w, Color32::TRANSPARENT);
            h_eff = h.max(min_h).max((g.size().y + 2.0 * pad).ceil() + link_h);
            card = Rect::from_min_size(card_top, vec2(w, h_eff));
            Some(e)
        } else {
            None
        };

        // cards run a touch paler since the v2 look pass
        let card_fill = paler(note_color_parts(&ann.color), 0.22);

        // ----- red pin, draggable anywhere on the page -----
        let pin_id = egui::Id::unique(("postit-pin", ann.id.clone()));
        let pin_rect = Rect::from_center_size(pin_pos, vec2(14.0, 14.0));
        ui.advance_cursor_after_rect(pin_rect);
        let pin_resp = ui.interact(pin_rect, pin_id, Sense::click_and_drag());
        self.note_context_menu(ann, &pin_resp);

        // ----- pencil thread — red while edited; steel for links -----
        if !card.contains(pin_pos) {
            let attach = edge_point_toward(card, pin_pos);
            let seed = egui::util::hash((ann.id.clone(), "thread"));
            let thread_color = if editing_this {
                if is_ext {
                    EXT_CLIP
                } else {
                    crate::theme::PIN_RED
                }
            } else if is_ext {
                EXT_CLIP
            } else {
                crate::theme::postit_thread()
            };
            links::hand_dashed_line(&ui.painter().clone(), pin_pos, attach, seed, thread_color);
        }
        let pin_radius = if pin_resp.hovered() || pin_resp.dragged() { 6.5 } else { 4.5 };
        let pin_ink = if is_ext {
            EXT_CLIP
        } else {
            crate::theme::PIN_RED
        };
        ui.painter().circle_filled(pin_pos, pin_radius, pin_ink);
        if pin_movable && (pin_resp.hovered() || pin_resp.dragged()) {
            ui.painter().text(
                pin_pos + vec2(8.0, -12.0),
                Align2::LEFT_BOTTOM,
                "drag pin",
                FontId::proportional(10.0),
                Color32::from_rgb(150, 150, 150),
            );
        }

        // interaction: pin + card + grip all register with stable ids
        let card_id = egui::Id::unique(("postit", ann.id.clone()));
        ui.advance_cursor_after_rect(card);
        let resp = ui.interact(card, card_id, Sense::click_and_drag());
        self.note_context_menu(ann, &resp);

        let grip_id = egui::Id::unique(("postit-grip", ann.id.clone()));
        let grip_rect = Rect::from_center_size(card.right_bottom() - vec2(8.0, 8.0), vec2(18.0, 18.0));
        ui.advance_cursor_after_rect(grip_rect);
        let grip_resp = ui.interact(grip_rect, grip_id, Sense::click_and_drag());

        let grain = self.ensure_grain(ui.ctx(), card_fill);
        let shadow = self.ensure_shadow(ui.ctx());
        let painter = ui.painter().clone();
        let lifted = resp.dragged();
        paint_paper(
            &painter,
            card,
            egui::util::hash(ann.id.clone()),
            card_fill,
            &grain,
            &shadow,
            lifted,
        );
        if editing.is_some() {
            // mark the writing area with the pin color ring while typing
            ui.painter().rect_stroke(
                card,
                CornerRadius {
                    nw: 3,
                    ne: 3,
                    se: 9,
                    sw: 3,
                },
                Stroke::new(2.0, pin_ink),
                egui::StrokeKind::Middle,
            );
        }

        // hover bar (stays up while the pointer is over the bar itself)
        if editing.is_none() {
            bars.push((ann.clone(), card));
        }

        // link furniture: the label naming the destination, then the
        // target's page thumbnail — the caption handwriting lives below
        if let Some((fp, page)) = &ext_fp_page {
            if let Some(label) = &label_text {
                let ink = if ext_title.is_some() {
                    Color32::from_rgb(62, 54, 45)
                } else {
                    Color32::from_rgb(130, 60, 50) // dead link reads red
                };
                let mut label = label.clone();
                let f = FontId::proportional(11.5);
                let g = ui.painter().layout_no_wrap(label.clone(), f.clone(), ink);
                if g.size().x > text_w {
                    let per = g.size().x / label.chars().count() as f32;
                    let keep = ((text_w - 9.0) / per).max(3.0) as usize;
                    let mut t: String = label.chars().take(keep).collect();
                    t.push('…');
                    label = t;
                }
                ui.painter().text(
                    card.min + vec2(pad, pad - 1.0),
                    Align2::LEFT_TOP,
                    label,
                    f,
                    ink,
                );
            }
            let tr = Rect::from_min_size(
                card.min + vec2(pad, pad + 15.0 + 3.0),
                vec2(text_w, thumb_rect_h),
            );
            // a photo print: the target page sits inside a thin white frame
            let fr = tr.expand(5.0);
            ui.painter().rect_filled(fr, 2.0, Color32::from_rgb(252, 250, 246));
            self.paint_thumb(ui, fp, *page, THUMB_CARD_Q, tr);
            ui.painter().rect_stroke(
                fr,
                CornerRadius::same(2),
                Stroke::new(1.0, Color32::from_black_alpha(45)),
                egui::StrokeKind::Inside,
            );
        }

        // text
        if let Some(mut editing) = editing {
            let edit_id = egui::Id::unique(("edit-note", editing.id.clone()));
            let mut buf = editing.buf.clone();
            let dark_ink = Color32::from_rgb(45, 45, 45);
            let mut layouter =
                |ui: &Ui, text: &dyn egui::TextBuffer, width: f32| -> std::sync::Arc<egui::Galley> {
                    crate::theme::layout_note(ui, text.as_str(), width, dark_ink)
                };
            let te = egui::TextEdit::multiline(&mut buf)
                .desired_width(text_w)
                .frame(egui::Frame::NONE)
                .layouter(&mut layouter)
                .id(edit_id);
            // a link card edits only its caption zone, under the thumbnail
            let edit_rect = if ext_fp_page.is_some() {
                Rect::from_min_max(
                    card.min + vec2(pad - 5.0, pad - 6.0 + link_h),
                    card.max - vec2(pad - 5.0, pad - 6.0),
                )
            } else {
                card.shrink2(vec2(pad - 5.0, pad - 6.0))
            };
            let resp = ui.put(edit_rect, te);
            editing.buf = buf;
            ui.memory_mut(|m| m.request_focus(edit_id));
            // key events bypass the input-method daemon here — this is the
            // per-keystroke round-trip that batches and freezes typing
            ui.output_mut(|o| o.ime = None);
            ui.painter().text(
                pos2(card.left(), card.bottom() + 12.0),
                Align2::LEFT_TOP,
                "Esc or click away to save",
                FontId::proportional(10.0),
                Color32::from_rgb(140, 140, 145),
            );
            if editor_should_commit(ui, &resp, card, editing_fresh) {
                let mut saved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
                saved.body = editing.buf.clone();
                saved.updated_at = now_secs();
                self.save_annotation(saved);
            } else {
                self.editing = Some(editing);
            }
        } else if ann.body.trim().is_empty() && !resp.hovered() {
            let hint = if ext_fp_page.is_some() {
                "right-click → edit the caption"
            } else {
                "double-click to write"
            };
            let hint_y = if ext_fp_page.is_some() {
                (card.min.y + link_h + card.bottom()) * 0.5
            } else {
                card.center().y
            };
            ui.painter().text(
                pos2(card.center().x, hint_y),
                Align2::CENTER_CENTER,
                hint,
                FontId::proportional(11.0),
                Color32::from_rgb(120, 120, 120),
            );
        } else if !ann.body.trim().is_empty() {
            let g = crate::theme::layout_note(
                ui,
                ann.body.as_str(),
                text_w,
                Color32::from_rgb(40, 40, 40),
            );
            let wob = vec2(
                (egui::util::hash((ann.id.clone(), "ix")) % 7) as f32 - 3.0,
                (egui::util::hash((ann.id.clone(), "iy")) % 7) as f32 - 3.0,
            );
            ui.painter().galley(
                card.min + vec2(pad, pad + link_h) + wob,
                g,
                Color32::from_rgb(40, 40, 40),
            );
        }

        // drag the card anywhere on the desk — freezes the auto-hang spot
        // FOR THIS VIEW MODE only (single and spread keep separate memories)
        if resp.dragged() {
            let delta = resp.drag_delta();
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            match &mut moved.anchor {
                Anchor::PostIt { card, card_s, .. }
                | Anchor::TextPin { card, card_s, .. }
                | Anchor::ExtPostIt { card, card_s, .. }
                | Anchor::ExtTextPin { card, card_s, .. } => {
                    let new_pos = [
                        cx + delta.x / page_rect.width(),
                        cy + delta.y / page_rect.height(),
                    ];
                    if self.facing {
                        *card_s = Some(new_pos);
                    } else {
                        *card = Some(new_pos);
                    }
                }
                _ => {}
            }
            self.save_annotation(moved);
        }
        // drag the pin to re-target (stays on the page) — geometric
        // notes only: a text note's pin means its passage, never moves
        if pin_movable && pin_resp.dragged() {
            let delta = pin_resp.drag_delta();
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            match &mut moved.anchor {
                Anchor::PostIt { x, y, .. } | Anchor::ExtPostIt { x, y, .. } => {
                    *x = (*x + delta.x / page_rect.width()).clamp(0.0, 1.0);
                    *y = (*y + delta.y / page_rect.height()).clamp(0.0, 1.0);
                }
                _ => {}
            }
            self.save_annotation(moved);
        }
        // drag the grip to resize (grows past the minimum when ink needs it)
        if grip_resp.dragged() {
            let delta = grip_resp.drag_delta();
            let [uw, uh] = size_stored.unwrap_or([w, h_eff]);
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            match &mut moved.anchor {
                Anchor::PostIt { size, .. }
                | Anchor::TextPin { size, .. }
                | Anchor::ExtPostIt { size, .. }
                | Anchor::ExtTextPin { size, .. } => {
                    let nw = (uw + delta.x).clamp(min_w, 520.0);
                    let nh = (uh + delta.y).clamp(min_h, 620.0);
                    *size = Some([nw, nh]);
                }
                _ => {}
            }
            self.save_annotation(moved);
        }
        if grip_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        }
        // clicking a link card follows the link — a signpost that only
        // points would be ink wasted. Dragging stays separate (6px), and
        // the caption is typed from the right-click menu instead: the
        // first half of a double-click already jumped away.
        if resp.clicked() {
            if let Some(t) = &ext_target {
                self.navigate_target(t.clone());
            }
        }
        if resp.double_clicked()
            && grip_resp.hovered() == false
            && !resp.dragged()
            && ext_target.is_none()
        {
            self.editing = Some(EditingNote::fresh(ann.id.clone(), ann.body.clone()));
        }
    }

    // ==================================================================
    // External-page link notes
    // ==================================================================

    /// The linked page itself, laid on the desk: a true-aspect photo of the
    /// target page with the paper's tilt, a slim charcoal strip naming the
    /// destination, the caption beneath. Clicking the photo jumps; dragging
    /// moves; the pin is steel — a link is a paperclip, not a pin.
    fn draw_ext_link_card(
        &mut self,
        ui: &mut Ui,
        ann: &Annotation,
        page_rect: Rect,
        auto: Option<[f32; 2]>,
        bars: &mut Vec<(Annotation, Rect)>,
    ) {
        let Some(target) = ann.anchor.ext_target().cloned() else { return };
        // a page of a library book (fingerprint, page), a picture pasted by
        // address, or a web page worn as its card — three origins, one photo
        let (web_url, web_pull): (Option<String>, WebPull) = match &target {
            LinkTarget::Image { url } => (Some(url.clone()), WebPull::Image),
            LinkTarget::WebPage { url } => (Some(url.clone()), WebPull::Page),
            LinkTarget::Page { .. } => (None, WebPull::Image),
            LinkTarget::Annotation(_) | LinkTarget::Url(_) => return,
        };
        let (fp, tpage) = match &target {
            LinkTarget::Page { book, page } => (book.clone(), *page),
            _ => (String::new(), 0),
        };
        let (pin_xy, pin_movable) = match &ann.anchor {
            Anchor::ExtPostIt { x, y, .. } => ([*x, *y], true),
            Anchor::ExtTextPin { span, .. } => {
                let preview = self.note_span_preview(&ann.id);
                (preview.as_ref().unwrap_or(span).pin(), false)
            }
            _ => return,
        };
        let (card_m, card_s_m, size) = match &ann.anchor {
            Anchor::ExtPostIt { card, card_s, size, .. }
            | Anchor::ExtTextPin { card, card_s, size, .. } => (*card, *card_s, *size),
            _ => (None, None, None),
        };
        let user_slot = if self.facing { card_s_m } else { card_m };
        let [cx, cy] = user_slot.or(auto).unwrap_or([0.42, 0.0]);

        let (book_title, label, tex, aspect) = if let Some(url) = &web_url {
            // a web note: its strip names the host. A picture is the
            // picture; a page wears its card image — or the generic
            // uniform the moment the site declines one
            let tex = match web_pull {
                WebPull::Page => Some(self.webpage_tex(ui.ctx(), url)),
                WebPull::Image => self.webimage_for(ui.ctx(), url, WebPull::Image),
            };
            let default_aspect = match web_pull {
                WebPull::Page => 9.0 / 16.0,
                WebPull::Image => 0.75,
            };
            let aspect = tex
                .as_ref()
                .map(|t| t.size_vec2().y / t.size_vec2().x)
                .unwrap_or(default_aspect);
            (
                None,
                format!("→ 🌐 {}", crate::webimage::host_of(url)),
                tex,
                aspect,
            )
        } else {
            let book_title = self.linked_book(&fp).map(|b| b.title);
            let label = format!(
                "→ {} · p. {}",
                book_title.clone().unwrap_or_else(|| "missing book".into()),
                tpage
            );
            let tex = self.thumb_for(&fp, tpage, THUMB_CARD_Q);
            let aspect = tex
                .as_ref()
                .map(|t| t.size_vec2().y / t.size_vec2().x)
                .unwrap_or(1.414);
            (book_title, label, tex, aspect)
        };
        let dead = if web_url.is_some() {
            // only plain web images read red when their fetch has failed —
            // a page note always wears *something*, that is the point
            web_pull == WebPull::Image
                && web_url
                    .as_ref()
                    .is_some_and(|u| self.webimage_failed_at(u))
        } else {
            book_title.is_none()
        };
        let label_ink = if dead {
            Color32::from_rgb(232, 120, 110)
        } else {
            Color32::from_rgb(216, 210, 200)
        };
        let pad = 4.0;
        // width is the only user dimension left; the photo's height is
        // always the page's own — a link card never stretches the page
        // it shows (a stale stored height would, so only width binds)
        let mut w = size.map(|s| s[0]).unwrap_or(EXT_PAGE_W).max(120.0);
        if w > page_rect.width() {
            w = page_rect.width() * 0.9;
        }
        let caption_w = w - 2.0 * pad;
        let caption_h = if ann.body.trim().is_empty() {
            0.0
        } else {
            crate::theme::layout_note(ui, ann.body.as_str(), caption_w, Color32::TRANSPARENT)
                .size()
                .y
                + 2.0 * pad
        };
        let strip_h = 20.0;
        let photo_h = w * aspect;
        let card = Rect::from_min_size(
            pos2(
                page_rect.min.x + cx * page_rect.width(),
                page_rect.min.y + cy * page_rect.height(),
            ),
            vec2(w, photo_h + strip_h + caption_h),
        );
        let photo = Rect::from_min_size(card.min, vec2(w, photo_h));

        // interaction rides the axis-aligned bounds — a 2° tilt is felt,
        // not measured
        ui.advance_cursor_after_rect(card);
        let resp = ui.interact(card, egui::Id::unique(("ext-card", ann.id.clone())), Sense::click_and_drag());
        self.note_context_menu(ann, &resp);
        let lifted = resp.dragged();

        // steel pin + thread to the card edge
        let pin_pos = pos2(
            page_rect.min.x + pin_xy[0] * page_rect.width(),
            page_rect.min.y + pin_xy[1] * page_rect.height(),
        );
        let pin_rect = Rect::from_center_size(pin_pos, vec2(14.0, 14.0));
        ui.advance_cursor_after_rect(pin_rect);
        let pin_resp = ui.interact(
            pin_rect,
            egui::Id::unique(("ext-pin", ann.id.clone())),
            Sense::click_and_drag(),
        );
        self.note_context_menu(ann, &pin_resp);
        if !card.contains(pin_pos) {
            let attach = edge_point_toward(card, pin_pos);
            let seed = egui::util::hash((ann.id.clone(), "ext-thread"));
            links::hand_dashed_line(&ui.painter().clone(), pin_pos, attach, seed, EXT_CLIP);
        }
        let pin_radius = if pin_resp.hovered() || pin_resp.dragged() { 6.0 } else { 4.0 };
        ui.painter().circle_filled(pin_pos, pin_radius, EXT_CLIP);

        // the photo, laid down — on the desk it casts its shadow
        // (a missing picture keeps its quiet placeholder)
        let shadow = self.ensure_shadow(ui.ctx());
        paint_page_photo(
            &ui.painter().clone(),
            Some(&shadow),
            tex.as_ref(),
            photo,
            tilt_angle_for(ann.id.clone()),
            lifted,
            &label,
            label_ink,
            strip_h,
        );

        // the caption band beneath the strip: live buffer while editing, ink after
        let editing_this = self.editing.as_ref().map(|e| e.id == ann.id).unwrap_or(false);
        let mut editing_fresh = false;
        let editing_open = editing_this;
        let editing = if editing_this {
            let e = self.editing.take().unwrap();
            editing_fresh = e.born.elapsed() < std::time::Duration::from_millis(350);
            Some(e)
        } else {
            None
        };
        let band = Rect::from_min_max(
            pos2(card.min.x + pad, photo.bottom() + strip_h + 2.0),
            pos2(card.max.x - pad, card.max.y - 1.0),
        );

        // a small paper chit under the page, holding the caption — the
        // same mat the sidebar tile carries, so the words sit on paper in
        // both places
        if !ann.body.trim().is_empty() || editing.is_some() {
            let mat_fill = [247u8, 243, 235];
            let grain = self.ensure_grain(ui.ctx(), mat_fill);
            paint_paper(
                &ui.painter().clone(),
                band.expand2(vec2(6.0, 5.0)),
                egui::util::hash((ann.id.clone(), "chit")),
                mat_fill,
                &grain,
                &shadow,
                false,
            );
        }
        if let Some(mut editing) = editing {
            let edit_id = egui::Id::unique(("edit-note", editing.id.clone()));
            let mut buf = editing.buf.clone();
            let dark_ink = Color32::from_rgb(45, 45, 45);
            let mut layouter =
                |ui: &Ui, text: &dyn egui::TextBuffer, width: f32| -> std::sync::Arc<egui::Galley> {
                    crate::theme::layout_note(ui, text.as_str(), width, dark_ink)
                };
            let te = egui::TextEdit::multiline(&mut buf)
                .desired_width(caption_w)
                .frame(egui::Frame::NONE)
                .layouter(&mut layouter)
                .id(edit_id);
            let resp = ui.put(band, te);
            editing.buf = buf;
            ui.memory_mut(|m| m.request_focus(edit_id));
            ui.output_mut(|o| o.ime = None);
            if editor_should_commit(ui, &resp, card, editing_fresh) {
                let mut saved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
                saved.body = editing.buf.clone();
                saved.updated_at = now_secs();
                self.save_annotation(saved);
            } else {
                self.editing = Some(editing);
            }
        } else if !ann.body.trim().is_empty() {
            let g = crate::theme::layout_note(ui, ann.body.as_str(), caption_w, Color32::from_rgb(40, 40, 40));
            let wob = vec2(
                (egui::util::hash((ann.id.clone(), "ix")) % 7) as f32 - 3.0,
                (egui::util::hash((ann.id.clone(), "iy")) % 7) as f32 - 3.0,
            );
            ui.painter().galley(band.min + wob, g, Color32::from_rgb(40, 40, 40));
        }

        // the hover bar (✎ edit, 🔗 add link, 🗑 delete) as for any note
        if !editing_open {
            bars.push((ann.clone(), card));
        }

        if resp.clicked() {
            self.navigate_target(target.clone());
        }
        if resp.dragged() {
            let delta = resp.drag_delta();
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            match &mut moved.anchor {
                Anchor::ExtPostIt { card: c, card_s: cs, .. }
                | Anchor::ExtTextPin { card: c, card_s: cs, .. } => {
                    let np = [
                        cx + delta.x / page_rect.width(),
                        cy + delta.y / page_rect.height(),
                    ];
                    if self.facing {
                        *cs = Some(np);
                    } else {
                        *c = Some(np);
                    }
                }
                _ => {}
            }
            self.save_annotation(moved);
        }
        if pin_movable && pin_resp.dragged() {
            let delta = pin_resp.drag_delta();
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            if let Anchor::ExtPostIt { x, y, .. } = &mut moved.anchor {
                *x = (*x + delta.x / page_rect.width()).clamp(0.0, 1.0);
                *y = (*y + delta.y / page_rect.height()).clamp(0.0, 1.0);
            }
            self.save_annotation(moved);
        }
    }

    /// The reflections: link notes from anywhere in the library that point
    /// AT this page, drawn as the SOURCE page's own photo, tilted, labeled
    /// «← Title · p. N». Clicking returns to the source; the dragged spot
    /// is remembered per destination in the store. Derived, never stored: a
    /// deleted source takes its clone with it.
    fn draw_ext_clones(&mut self, ui: &mut Ui, page_no: u32, page_rect: Rect) {
        let Some(list) = self.incoming.get(&page_no).cloned() else { return };
        let fp_here = self.book.fingerprint.clone();
        for (i, inc) in list.iter().enumerate() {
            let tex = self.thumb_for(&inc.src_book_fp, inc.from_page, THUMB_CARD_Q);
            let aspect = tex
                .as_ref()
                .map(|t| t.size_vec2().y / t.size_vec2().x)
                .unwrap_or(1.414);
            let w = EXT_CLONE_W.min(page_rect.width() * 0.2);
            let strip_h = 16.0;
            let h = w * aspect + strip_h;
            let slot = crate::store::with_store(&self.store, |s| {
                s.ext_slot(&inc.src_note_id, &fp_here, page_no)
            })
            .ok()
            .flatten();
            let wn = w / page_rect.width();
            let hn = (h + 6.0) / page_rect.height();
            let [cx, cy] = slot.unwrap_or([1.0 - wn - 0.02, 0.02 + i as f32 * (hn + 0.012)]);
            let card = Rect::from_min_size(
                pos2(
                    page_rect.min.x + cx * page_rect.width(),
                    page_rect.min.y + cy * page_rect.height(),
                ),
                vec2(w, h),
            );
            ui.advance_cursor_after_rect(card);
            let resp = ui.interact(card, egui::Id::unique(("ext-clone", inc.src_note_id.clone())), Sense::click_and_drag());
            let lifted = resp.dragged();
            let shadow = self.ensure_shadow(ui.ctx());
            let label = format!("← {} · p. {}", inc.src_book_title, inc.from_page);
            paint_page_photo(
                &ui.painter().clone(),
                Some(&shadow),
                tex.as_ref(),
                Rect::from_min_size(card.min, vec2(w, h - strip_h)),
                tilt_angle_for(inc.src_note_id.clone()),
                lifted,
                &label,
                Color32::from_rgb(216, 210, 200),
                strip_h,
            );
            resp.clone().on_hover_text(format!(
                "pointed here from {} · p. {} — click to return",
                inc.src_book_title, inc.from_page
            ));
            if resp.clicked() {
                // a round trip: back to the page that pointed here
                self.jump_to_source(&inc.src_book_fp, inc.from_page);
            }
            if resp.dragged() {
                let delta = resp.drag_delta();
                let nx = (cx + delta.x / page_rect.width()).clamp(0.0, 1.0);
                let ny = (cy + delta.y / page_rect.height()).clamp(0.0, 1.0);
                crate::store::with_store(&self.store, |s| {
                    s.set_ext_slot(&inc.src_note_id, &fp_here, page_no, nx, ny)
                })
                .ok();
                ui.ctx().request_repaint();
            }
        }
    }

    // ==================================================================
    // Marginalia
    // ==================================================================

    fn draw_margin_note(
        &mut self,
        ui: &mut Ui,
        ann: &Annotation,
        strip: Rect,
        page_rect: Rect,
        bars: &mut Vec<(Annotation, Rect)>,
        solved: Option<(f32, f32)>, // (box top, wrap width) from the margin solver
    ) {
        // marginalia = white chalk handwriting floating on the desk.
        // No card. The note's color only shows in the connector + anchor dot.
        let ink = crate::theme::NOTE_CHALK;
        let thread = note_color_ui(&ann.color);
        // a geometric note's dot keeps its stored height; a note born from
        // words derives its dot from the line holding the passage's last
        // word — and is snapped: that dot is not draggable
        let preview = self.note_span_preview(&ann.id);
        let (y_frac, snapped, span) = match ann.anchor {
            Anchor::Margin { y } => (y, false, None),
            Anchor::TextMargin { ref span } => {
                // a mid-drag span moves the dot and its mark ahead of the store
                let sp = preview.as_ref().unwrap_or(span);
                (sp.margin_y(), true, Some(sp))
            }
            _ => return,
        };

        // the dot never moves; the solver may widen the wrap and slide the
        // box down the strip when boxes crowd — the thread stays attached
        let text_w = solved.map(|s| s.1).unwrap_or(strip.width() - 12.0);
        let box_top = solved
            .map(|s| s.0)
            .unwrap_or_else(|| strip.top() + y_frac * page_rect.height());
        let y_screen = strip.top() + y_frac * page_rect.height();

        // measure the text so the interaction area fits the handwriting
        let probe_text = if ann.body.is_empty() {
            "…".to_string()
        } else {
            ann.body.clone()
        };
        let probe = crate::theme::layout_note(ui, probe_text.as_str(), text_w, ink);
        let h = (probe.size().y + 8.0).max(42.0);
        // widening grows outward from the page: on a left strip the box's
        // right edge stays put and the box grows leftward
        let rect = if strip.right() <= page_rect.left() + 1.0 {
            let right = strip.left() + 4.0 + (strip.width() - 12.0);
            Rect::from_min_max(pos2(right - text_w, box_top), pos2(right, box_top + h))
        } else {
            Rect::from_min_size(pos2(strip.left() + 4.0, box_top), vec2(text_w, h))
        };

        // the anchor dot on the page edge is itself draggable: grabbing it
        // re-targets which passage this marginalia points at
        // anchor mirrors with the sheet: left sheets anchor on their right
        // (spine-side) edge, right sheets on their left edge — the thread
        // always crosses the full page as the underline
        let anchor_on_right = strip.right() <= page_rect.left() + 1.0;
        let anchor_pt = pos2(
            if anchor_on_right {
                page_rect.right()
            } else {
                page_rect.left()
            },
            y_screen,
        );
        let dot_id = egui::Id::unique(("margin-anchor", ann.id.clone()));
        let dot_rect = Rect::from_center_size(anchor_pt, vec2(14.0, 14.0));
        ui.advance_cursor_after_rect(dot_rect);
        let dot_resp = ui.interact(dot_rect, dot_id, Sense::click_and_drag());

        // connector thread from page-edge anchor to the text — a pencil
        // dotted trail, wobbling deterministically per note. For a text
        // note the thread lands on the span's last word: the pin is the
        // passage's end, and the mark beneath it does the pointing.
        let to = match span {
            Some(sp) => {
                let [tx, ty] = sp.thread_end();
                pos2(
                    page_rect.min.x + tx * page_rect.width(),
                    page_rect.min.y + ty * page_rect.height(),
                )
            }
            None => pos2(rect.left() - 6.0, rect.top() + 12.0),
        };
        if let Some(sp) = span {
            paint_text_mark(ui.painter(), page_rect, &sp.lines, true);
        }
        let seed = egui::util::hash(ann.id.clone());
        links::hand_dashed_line(&ui.painter().clone(), anchor_pt, to, seed, crate::theme::CONNECTOR);
        let dot_radius = if dot_resp.hovered() || dot_resp.dragged() { 6.0 } else { 4.0 };
        ui.painter().circle_filled(anchor_pt, dot_radius, thread);
        if !snapped && (dot_resp.hovered() || dot_resp.dragged()) {
            ui.painter().text(
                pos2(anchor_pt.x - 8.0, anchor_pt.y - 14.0),
                Align2::RIGHT_CENTER,
                "drag to re-target",
                FontId::proportional(10.0),
                Color32::from_rgb(140, 140, 145),
            );
        }

        if self.editing.as_ref().map(|e| e.id == ann.id).unwrap_or(false) {
            let mut editing = self.editing.take().unwrap();
            let fresh = editing.born.elapsed() < std::time::Duration::from_millis(350);
            let edit_id = egui::Id::unique(("edit-note", editing.id.clone()));
            // only a ghost outline marks the editing area — the words float
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(3),
                Stroke::new(1.0, Color32::from_white_alpha(45)),
                egui::StrokeKind::Middle,
            );
            let mut buf = editing.buf.clone();
            let mut layouter =
                |ui: &Ui, text: &dyn egui::TextBuffer, width: f32| -> std::sync::Arc<egui::Galley> {
                    crate::theme::layout_note(ui, text.as_str(), width, ink)
                };
            let te = egui::TextEdit::multiline(&mut buf)
                .desired_width(rect.width())
                .frame(egui::Frame::NONE)
                .layouter(&mut layouter)
                .id(edit_id);
            let resp = ui.put(rect, te);
            editing.buf = buf;
            ui.memory_mut(|m| m.request_focus(edit_id));
            // key events bypass the input-method daemon here — this is the
            // per-keystroke round-trip that batches and freezes typing
            ui.output_mut(|o| o.ime = None);
            ui.painter().text(
                pos2(rect.left(), rect.bottom() + 12.0),
                Align2::LEFT_TOP,
                "Esc or click away to save",
                FontId::proportional(10.0),
                Color32::from_rgb(140, 140, 145),
            );
            if editor_should_commit(ui, &resp, rect, fresh) {
                let mut saved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
                saved.body = editing.buf.clone();
                saved.updated_at = now_secs();
                self.save_annotation(saved);
            } else {
                self.editing = Some(editing);
            }
            return;
        }

        // interaction at the text's exact position, with a stable id
        let card_id = egui::Id::unique(("margin", ann.id.clone()));
        ui.advance_cursor_after_rect(rect);
        let resp = ui.interact(rect, card_id, Sense::click_and_drag());
        self.note_context_menu(ann, &resp);
        let r = rect;

        if ann.body.trim().is_empty() {
            ui.painter().text(
                r.left_bottom() + vec2(2.0, -2.0),
                Align2::LEFT_BOTTOM,
                "double-click to write",
                FontId::proportional(11.0),
                Color32::from_rgb(90, 95, 104),
            );
        } else {
            let g = crate::theme::layout_note(ui, ann.body.as_str(), r.width(), ink);
            ui.painter().galley(r.min, g, ink);
        }

        // hover bar (stays up while the pointer is over the bar itself)
            bars.push((ann.clone(), r));

        // vertical drag re-anchors the note height (card OR its anchor dot)
        if !snapped && resp.dragged() {
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            if let Anchor::Margin { y } = &mut moved.anchor {
                *y = (*y + resp.drag_delta().y / page_rect.height()).clamp(0.0, 1.0);
            }
            self.save_annotation(moved);
        }
        if !snapped && dot_resp.dragged() {
            let mut moved = self.fetch_annotation(&ann.id).unwrap_or_else(|| ann.clone());
            if let Anchor::Margin { y } = &mut moved.anchor {
                *y = (*y + dot_resp.drag_delta().y / page_rect.height()).clamp(0.0, 1.0);
            }
            self.save_annotation(moved);
        }
        if resp.double_clicked() {
            self.editing = Some(EditingNote::fresh(ann.id.clone(), ann.body.clone()));
        }
    }

    // ==================================================================
    // Shared note UI bits
    // ==================================================================

    /// Duplicate: same ink, color and page on a fresh id and pin spot.
    /// The card slot is not carried over — it re-hugs the new pin like a
    /// fresh spawn would, so the copy reads as a new note, not a shadow.
    fn duplicate_note(&mut self, ann: &Annotation) {
        let now = now_secs();
        let mut dup = ann.clone();
        dup.id = uuid::Uuid::new_v4().to_string();
        dup.created_at = now;
        dup.updated_at = now;
        match &mut dup.anchor {
            Anchor::PostIt { x, y, card, card_s, .. } => {
                *x = nudge_frac(*x, 0.035);
                *y = nudge_frac(*y, 0.035);
                *card = None; // re-hug: hang beside its own new pin
                *card_s = None;
            }
            // a text note's duplicate keeps the same words — same
            // passage, fresh note; only its card slot is lost
            Anchor::TextPin { card, card_s, .. } => {
                *card = None;
                *card_s = None;
            }
            Anchor::Margin { y } => {
                *y = nudge_frac(*y, 0.055);
            }
            // margins are snapped: the duplicate hangs beside the same
            // line, the solver finds room for it
            Anchor::TextMargin { .. } => {}
            // a link note duplicates with its destination (and words, if
            // it married any): geometry nudges like the plain post-it
            Anchor::ExtPostIt { x, y, card, card_s, .. } => {
                *x = nudge_frac(*x, 0.035);
                *y = nudge_frac(*y, 0.035);
                *card = None;
                *card_s = None;
            }
            Anchor::ExtTextPin { card, card_s, .. } => {
                *card = None;
                *card_s = None;
            }
        }
        crate::store::with_store(&self.store, |s| s.insert_annotation(self.book.id, &dup)).ok();
        self.annotations.push(dup);
    }

    /// Delete a note and every link touching it (outgoing and incoming),
    /// so no orphan connections survive the note.
    fn delete_note(&mut self, id: &str) {
        crate::store::with_store(&self.store, |s| {
            s.delete_annotation(id).ok();
            for (src, link_id, target) in s.links_of_book(self.book.id).unwrap_or_default() {
                let points_here = matches!(&target, LinkTarget::Annotation(dst) if dst == id);
                if src == id || points_here {
                    s.delete_link(&link_id).ok();
                }
            }
            Ok(())
        })
        .ok();
        self.annotations.retain(|a| a.id != id);
        if self.editing.as_ref().is_some_and(|e| e.id == id) {
            self.editing = None;
        }
        self.refresh_incoming();
    }

    /// Right-click on any note — desk or sidebar — duplicates or deletes it.
    fn note_context_menu(&mut self, ann: &Annotation, resp: &egui::Response) {
        resp.context_menu(|ui| {
            // the pull of a web note's picture — none for library pages
            let web_target: Option<(String, WebPull)> = match ann.anchor.ext_target() {
                Some(LinkTarget::Image { url }) => Some((url.clone(), WebPull::Image)),
                Some(LinkTarget::WebPage { url }) => Some((url.clone(), WebPull::Page)),
                _ => None,
            };
            if ann.anchor.ext_target().is_some()
                && ui
                    .button("Change target")
                    .on_hover_text("re-point this link — another book's page, an image, a site")
                    .clicked()
            {
                let arm = match ann.anchor.ext_target() {
                    Some(LinkTarget::Image { .. }) => PickArm::Image,
                    Some(LinkTarget::WebPage { .. }) => PickArm::WebPage,
                    _ => PickArm::Page,
                };
                self.open_link_picker(None, None, Some(ann.id.clone()), arm);
                ui.close();
                ui.ctx().request_repaint();
            }
            if let Some((url, pull)) = &web_target
                && ui
                    .button("↻ Reload picture")
                    .on_hover_text(if *pull == WebPull::Page {
                        "look again for the page's card image; the desk keeps the answer"
                    } else {
                        "fetch the picture again; the desk keeps the answer"
                    })
                    .clicked()
            {
                self.refresh_webimage(url);
                ui.close();
                ui.ctx().request_repaint();
            }
            // the note's paper: the five note tones, the same row the
            // tabs' tip menu carries — the one property nothing could
            // change before
            let recolorable = matches!(
                ann.anchor.kind(),
                "postit" | "textpin" | "extpostit" | "exttextpin"
            );
            if recolorable {
                let mut picked: Option<String> = None;
                ui.horizontal(|row| {
                    row.weak("color:");
                    for (name, rgb) in crate::model::NOTE_COLORS {
                        let is_now = name == &ann.color;
                        if row
                            .button(
                                egui::RichText::new(if is_now { "◆" } else { "■" })
                                    .color(Color32::from_rgb(rgb[0], rgb[1], rgb[2])),
                            )
                            .clicked()
                        {
                            picked = Some(name.to_string());
                        }
                    }
                });
                if let Some(name) = picked {
                    if let Some(mut a) = self.fetch_annotation(&ann.id) {
                        a.color = name;
                        a.updated_at = now_secs();
                        self.save_annotation(a);
                    }
                    ui.close();
                    ui.ctx().request_repaint();
                }
            }
            if !ann.body.trim().is_empty() && ui.button("📋 Copy note text").clicked() {
                ui.ctx().copy_text(ann.body.clone());
                ui.close();
            }
            if ann.anchor.ext_target().is_some()
                && ui.button("Edit caption").clicked()
            {
                self.editing = Some(EditingNote::fresh(ann.id.clone(), ann.body.clone()));
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("Duplicate note")
                .on_hover_text("same ink, fresh pin spot")
                .clicked()
            {
                self.duplicate_note(ann);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("Delete note")
                .on_hover_text("remove the note and its links")
                .clicked()
            {
                self.delete_note(&ann.id);
                ui.close();
                ui.ctx().request_repaint();
            }
        });
    }

    /// Right-click on held words: quick-create from the selection — the
    /// same births the bar buttons offer, taken by the very same methods
    /// (a mapping still in flight is claimed and fulfilled on arrival,
    /// exactly as the bar buttons do it). Extras: a tab for the page you
    /// are on, and the passage's words on the clipboard.
    fn passage_context_menu(
        &mut self,
        resp: &egui::Response,
        page_no: u32,
        page_rect: Rect,
        postit_min: [f32; 2],
    ) {
        resp.context_menu(|ui| {
            if ui
                .button("📌 Create Post-it")
                .on_hover_text("the words become a pinned note")
                .clicked()
            {
                self.arm_or_text_note(ArmMode::PostIt);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🗒 Create Marginalia")
                .on_hover_text("the words become marginal text")
                .clicked()
            {
                self.arm_or_text_note(ArmMode::Margin);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🔗 Link external page")
                .on_hover_text("pin another book's page, anchored to these words")
                .clicked()
            {
                self.arm_or_link();
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🌐 Link web image")
                .on_hover_text("paste a picture's address, anchored to these words")
                .clicked()
            {
                self.arm_or_web();
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("📰 Link web page")
                .on_hover_text("paste a site's address — its card image, anchored to these words")
                .clicked()
            {
                self.arm_or_webpage();
                ui.close();
                ui.ctx().request_repaint();
            }
            ui.separator();
            if ui
                .button("🔖 Bookmark this page")
                .on_hover_text("a tab at this page's top edge, named as it takes")
                .clicked()
            {
                self.place_at(ArmMode::Flag, page_no, page_rect.width(), [0.5, 0.0], postit_min);
                ui.close();
                ui.ctx().request_repaint();
            }
            let has_quote = self
                .mapped
                .as_ref()
                .is_some_and(|(pg, s)| *pg == page_no && !s.quote.trim().is_empty());
            if has_quote && ui.button("📋 Copy the passage").clicked() {
                if let Some((_, span)) = self.mapped.as_ref() {
                    ui.ctx().copy_text(span.quote.clone());
                }
                ui.close();
            }
        });
    }

    /// Right-click on bare paper — nothing held, nothing armed: the
    /// create-here menu. Every toolbar placement delivered at the pointer,
    /// so a note never demands the trip up top; links record the pin where
    /// the pointer was and open their picker.
    fn page_context_menu(
        &mut self,
        resp: &egui::Response,
        page_no: u32,
        page_rect: Rect,
        postit_min: [f32; 2],
    ) {
        resp.context_menu(|ui| {
            let Some(p) = resp
                .interact_pointer_pos()
                .or_else(|| resp.hover_pos())
            else {
                return;
            };
            let at = norm_page_pt(p, page_rect);
            if ui
                .button("📌 Post-it here")
                .on_hover_text("a fresh note at this very spot")
                .clicked()
            {
                self.place_at(ArmMode::PostIt, page_no, page_rect.width(), at, postit_min);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🗒 Marginalia here")
                .on_hover_text("chalk beside the page, at this height")
                .clicked()
            {
                self.place_at(ArmMode::Margin, page_no, page_rect.width(), at, postit_min);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🔖 Tab")
                .on_hover_text("a bookmark tab, at its page's address")
                .clicked()
            {
                self.place_at(ArmMode::Flag, page_no, page_rect.width(), at, postit_min);
                ui.close();
                ui.ctx().request_repaint();
            }
            ui.separator();
            if ui
                .button("🔗 External page here")
                .on_hover_text("the pin lands here; the picker decides the target")
                .clicked()
            {
                self.open_link_picker(None, Some(at), None, PickArm::Page);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("🌐 Web image here")
                .on_hover_text("paste a picture's address; the pin lands here")
                .clicked()
            {
                self.open_link_picker(None, Some(at), None, PickArm::Image);
                ui.close();
                ui.ctx().request_repaint();
            }
            if ui
                .button("📰 Web page here")
                .on_hover_text("paste a page's address; the pin lands here")
                .clicked()
            {
                self.open_link_picker(None, Some(at), None, PickArm::WebPage);
                ui.close();
                ui.ctx().request_repaint();
            }
        });
    }

    fn note_hover_bar(&mut self, ui: &mut Ui, ann: &Annotation, rect: Rect) {
        let bar_y = (rect.min.y - BAR_H - 4.0).max(4.0);
        let bar = Rect::from_min_size(pos2(rect.min.x, bar_y), vec2(rect.width(), BAR_H));

        // the bar shows while the pointer is anywhere on card or bar
        if !(ui.rect_contains_pointer(bar) || ui.rect_contains_pointer(rect)) {
            return;
        }
        // The bar must stay interactive: a child ui built with
        // UiBuilder::invisible() is disabled in egui 0.37+, so every widget
        // inside it was dead (hover never registered). Place the buttons
        // directly at absolute rects instead — same idiom as the page ruler.
        let cell = |ix: f32| Rect::from_min_size(pos2(bar.min.x + ix, bar.min.y), vec2(22.0, BAR_H));
        if ui
            .put(cell(0.0), egui::Button::new("✎").small())
            .on_hover_text("edit")
            .clicked()
        {
            self.editing = Some(EditingNote::fresh(ann.id.clone(), ann.body.clone()));
        }
        if ui
            .put(cell(26.0), egui::Button::new("🔗").small())
            .on_hover_text("add link")
            .clicked()
        {
            self.link_dialog = Some(links::LinkDialog::new(
                &ann.id,
                self.book.fingerprint.clone(),
                self.page,
            ));
        }
        if ui
            .put(cell(52.0), egui::Button::new("🗑").small())
            .on_hover_text("delete")
            .clicked()
        {
            self.delete_note(&ann.id);
        }
        let outgoing = crate::store::with_store(&self.store, |s| s.links_for(&ann.id))
            .unwrap_or_default();
        // one → per outgoing link (up to three): each jumps to its own
        // destination — another note, a page, or a URL
        for (ix, (_, target)) in outgoing.iter().enumerate().take(3) {
            let tip = format!("jump to {}", links::describe(target));
            if ui
                .put(cell(78.0 + 26.0 * ix as f32), egui::Button::new("→").small())
                .on_hover_text(tip)
                .clicked()
            {
                self.navigate_target(target.clone());
            }
        }
    }

    /// Draw note↔note link curves for annotations on this page.
    fn draw_link_overlays(&mut self, ui: &mut Ui, sheets: &[(u32, Rect, Vec<Annotation>)]) {
        let links = crate::store::with_store(&self.store, |s| s.links_of_book(self.book.id))
            .unwrap_or_default();
        let active_src = self
            .link_dialog
            .as_ref()
            .map(|d| d.from.clone())
            .unwrap_or_default();

        // resolve every annotation id to its on-desk focus point
        let mut placed: Vec<(String, Pos2)> = Vec::new();
        for (_page_no, rect, anns) in sheets {
            for a in anns {
                placed.push((a.id.clone(), card_focus(a, *rect)));
            }
        }

        for (src, _link_id, target) in &links {
            let src_pos = placed.iter().find(|(id, _)| id == src).map(|(_, p)| *p);
            match target {
                LinkTarget::Annotation(dst) => {
                    let dst_pos = placed.iter().find(|(id, _)| id == dst).map(|(_, p)| *p);
                    if let (Some(a), Some(b)) = (src_pos, dst_pos) {
                        links::hand_dashed_line(
                            &ui.painter().clone(),
                            a,
                            b,
                            egui::util::hash((src.clone(), dst.clone())),
                            Color32::from_rgb(125, 95, 170),
                        );
                    }
                }
                _ if src == &active_src => {
                    if let Some(a) = src_pos {
                        ui.painter().circle_filled(
                            a,
                            7.0,
                            Color32::from_rgba_unmultiplied(125, 95, 170, 140),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    // ==================================================================
    // Notes index strip
    // ==================================================================

    /// Sort key: reading order — page, then anchor y (top to bottom),
    /// then anchor x (left to right). Marginalia has no x; its thread
    /// anchors the page edge, so it sorts by y alone and reads before the
    /// post-its of the same height band (the margin hangs beside the text).
    fn anchor_sort_key(ann: &Annotation) -> (u32, u32, u32) {
        let page = ann.page;
        match ann.anchor {
            Anchor::PostIt { x, y, .. } => (page, (y * 1000.0).round() as u32, (x * 1000.0).round() as u32),
            Anchor::TextPin { ref span, .. } => {
                let [px, py] = span.pin();
                (page, (py * 1000.0).round() as u32, (px * 1000.0).round() as u32)
            }
            Anchor::Margin { y } => (
                page,
                (y * 1000.0).round() as u32,
                0, // margin strip sits beside the page's left edge
            ),
            Anchor::TextMargin { ref span } => (
                page,
                (span.margin_y() * 1000.0).round() as u32,
                0,
            ),
            Anchor::ExtPostIt { x, y, .. } => {
                (page, (y * 1000.0).round() as u32, (x * 1000.0).round() as u32)
            }
            Anchor::ExtTextPin { ref span, .. } => {
                let [px, py] = span.pin();
                (page, (py * 1000.0).round() as u32, (px * 1000.0).round() as u32)
            }
        }
    }

    /// The notes strip as a strip of celluloid film laid ON the desk: the
    /// workspace keeps running beneath the translucent base, the drop
    /// shadow is the post-its' own (same offset, same light), so the film
    /// reads as part of the same pile of desk objects.
    /// The notes strip: pinned sidebar UI, 20%-transparent Midnight, laid
    /// over the full-width desk. Pages, notes and the dot grid show
    /// through the translucency and pan beneath like anywhere else; the
    /// strip's own contents respond to nothing — no wheel, no drag — so
    /// the sidebar itself never moves — except that wheel-over-strip now
    /// scrolls the strip (the desk politely skips those events).
    fn notes_film_rect(&self, avail: Rect) -> Rect {
        Rect::from_min_max(
            pos2(avail.right() - 294.0, self.toolbar_bottom + 10.0),
            pos2(avail.right() - 8.0, avail.bottom() - 8.0),
        )
    }

    fn notes_film(&mut self, ui: &mut Ui) {
        // fresh screen truth: the panel path can hold a stale window size
        // across resizes; the context always knows the live client, so the
        // film anchors to it and paints in its own layer, with its own —
        // fresh, every frame — clip. Nothing stale can drag it off-screen.
        let avail = ui.ctx().content_rect();
        let film = self.notes_film_rect(avail);
        egui::Area::new(egui::Id::unique("notes-film-layer"))
            .order(egui::Order::Middle)
            .fixed_pos(film.min)
            .show(ui.ctx(), |ui| {
        // the film lies on the desk: clicks and drags on the strip must
        // not reach paper, ruler or cards underneath
        let _ = ui.allocate_rect(film, egui::Sense::click_and_drag());

        // soft drop shadow — the post-its' blurred sprite, same offset
        let shadow = self.ensure_shadow(ui.ctx());
        let q = film.expand2(vec2(22.0, 22.0));
        let mut sm = egui::Mesh::default();
        sm.texture_id = shadow.id();
        for (pt, uv) in [
            (q.left_top(), pos2(0.0, 0.0)),
            (q.right_top(), pos2(1.0, 0.0)),
            (q.right_bottom(), pos2(1.0, 1.0)),
            (q.left_bottom(), pos2(0.0, 1.0)),
        ] {
            sm.vertices.push(egui::epaint::Vertex {
                pos: pt + vec2(2.0, 3.5),
                color: Color32::from_black_alpha(150),
                uv,
            });
        }
        sm.indices.extend([0u32, 1, 2, 0, 2, 3]);
        ui.painter().add(egui::Shape::mesh(sm));

        // translucent Midnight base + a wisp of emulsion grain
        ui.painter().rect_filled(film, 0.0, crate::theme::film_midnight());
        #[cfg(debug_assertions)]
        if std::env::var("MARGINAL_FILM_TRACE").as_deref() == Ok("1") {
            eprintln!(
                "[film-trace] max={:?} clip={:?} film={:?} pan=({:.0},{:.0}) z={:.2}",
                ui.max_rect(),
                ui.painter().clip_rect(),
                film,
                self.pan.x,
                self.pan.y,
                self.zoom
            );
        }
        let painter = ui.painter().clone();
        for (tint, alpha) in [([245u8, 235, 220], 10), ([10, 12, 34], 16)] {
            let grain = self.ensure_grain(ui.ctx(), tint);
            let ns = 46.0;
            let mut mesh = egui::Mesh::default();
            mesh.texture_id = grain.id();
            for (pt, uv) in [
                (film.left_top(), pos2(0.0, 0.0)),
                (film.right_top(), pos2(film.width() / ns, 0.0)),
                (
                    film.right_bottom(),
                    pos2(film.width() / ns, film.height() / ns),
                ),
                (film.left_bottom(), pos2(0.0, film.height() / ns)),
            ] {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: pt,
                    color: Color32::from_rgba_unmultiplied(tint[0], tint[1], tint[2], alpha),
                    uv,
                });
            }
            mesh.indices.extend([0u32, 1, 2, 0, 2, 3]);
            painter.add(egui::Shape::mesh(mesh));
        }

                // content, in a sub-ui exactly over the film
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .id_salt("notes-film-body")
                        .max_rect(film.shrink2(vec2(6.0, 6.0))),
                    |ui| {
                        self.notes_body(ui);
                    },
                );
            },
        );
    }

    /// The strip's contents: every annotation rendered as it appears on
    /// the desk — post-its as real paper tiles (fixed width), marginalia
    /// as white chalk handwriting (fixed width) — grouped by page,
    /// ordered by reading position. Moving pins on the desk re-orders
    /// the strip.
    fn notes_body(&mut self, ui: &mut Ui) {
        // the pinned bookmark shelf first (never scrolls away): a fixed
        // signpost between the strip's edge and the scrolling film
        if !self.flags.is_empty() {
            self.bookmark_shelf(ui);
            ui.add_space(4.0);
            ui.separator();
        }

        ui.add_space(6.0);
        ui.heading("Notes in book order");
        ui.add_space(4.0);

        let mut anns = self.annotations.clone();
        anns.sort_by_key(Self::anchor_sort_key);

        // every link of the book, grouped under its source, so the strip can
        // attach connections directly to the note they belong to
        let links_by_src = links::group_by_src(
            crate::store::with_store(&self.store, |s| s.links_of_book(self.book.id))
                .unwrap_or_default(),
        );

        let tile_w = ui.available_width() - 24.0;

        // the strip scrolls on the wheel while the pointer rides it
        // (hovering the strip is the strip's business, not the desk's);
        // content drags stay dead — only the scrollbar and the wheel move it
        let strip = ScrollArea::vertical()
            .scroll_source(egui::containers::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: egui::containers::scroll_area::DragScroll::Never,
                mouse_wheel: true,
            })
            .show(ui, |ui| {
            let mut last_page: Option<u32> = None;
            for ann in &anns {
                // page group headers — a thin amber chapter-rule
                if last_page != Some(ann.page) {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("p. {}", ann.page))
                                .strong()
                                .color(crate::theme::CHAPTER_MARK),
                        );
                        let label = self
                            .chapter_marks
                            .iter()
                            .filter(|(p, _)| *p == ann.page)
                            .map(|(_, t)| t.clone())
                            .next();
                        if let Some(t) = label {
                            ui.label(egui::RichText::new(t).weak().small());
                        }
                    });
                    ui.separator();
                    last_page = Some(ann.page);
                }

                match ann.anchor {
                    Anchor::PostIt { .. } | Anchor::TextPin { .. } => {
                        self.sidebar_postit(ui, ann, tile_w);
                    }
                    Anchor::ExtPostIt { .. } | Anchor::ExtTextPin { .. } => {
                        self.sidebar_ext_link(ui, ann, tile_w);
                    }
                    Anchor::Margin { .. } | Anchor::TextMargin { .. } => {
                        self.sidebar_margin(ui, ann, tile_w);
                    }
                }

                // connections ride with their note — click to jump, ✕ to remove
                if let Some(rows) = links_by_src.get(&ann.id) {
                    for (link_id, target) in rows {
                        self.sidebar_link_row(ui, link_id, target);
                    }
                }
            }
            if anns.is_empty() {
                ui.label(
                    egui::RichText::new("No notes yet — arm 📌 or 🗒 and click the page.").weak(),
                );
            }
            ui.add_space(24.0);

            // pointed here: the clones' index — pages elsewhere that point
            // at this book, each clickable back to its source
            self.notes_pointed_here(ui);
        });

        self.scroll_trace(format!(
            "pass done: wish_left={:?} offset={:?} unclamped={:?}",
            self.strip_focus.clone(),
            strip.state.clamped_offset(),
            strip.state.unclamped_offset()
        ));

        // one strip pass, one chance: a wish not granted by a tile this
        // pass dies here — it can never linger into some later frame
        self.strip_focus = None;

        // footer: sidecar buttons (moved over from the links panel)
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("⬆ Export sidecar").clicked() {
                    let res = crate::store::with_store(&self.store, |s| {
                        let book = s.book_by_id(self.book.id)?;
                        Ok(crate::sidecar::export(s, &book)?) as anyhow::Result<std::path::PathBuf>
                    });
                    match res {
                        Ok(path) => {
                            self.toast_at = ui.input(|i| i.time);
                            self.toast_out = Some(format!("exported: {}", path.display()));
                        }
                        Err(e) => self.error = Some(format!("export failed: {e}")),
                    }
                }
                if ui.button("⬇ Import sidecar").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Marginal sidecar", &["json"])
                        .pick_file()
                    {
                        let res =
                            crate::store::with_store(&self.store, |s| crate::sidecar::import(s, &path));
                        match res {
                            Ok((a, u, l)) => {
                                self.reload_annotations();
                                self.toast_at = ui.input(|i| i.time);
                                self.toast_out =
                                    Some(format!("imported: +{a} new, ~{u} updated, +{l} links"));
                            }
                            Err(e) => self.error = Some(format!("import failed: {e}")),
                        }
                    }
                }
            });
            if let Some(t) = self.toast_out.clone() {
                ui.label(egui::RichText::new(t).small().color(Color32::from_rgb(50, 110, 50)));
                let now = ui.input(|i| i.time);
                if now - self.toast_at > 8.0 {
                    self.toast_out = None;
                }
            }
        });
    }

    /// The pinned bookmark shelf: one quiet header bar with its chevron,
    /// then the flat tabs. It never scrolls away — only the notes film
    /// below it rides the wheel. When the tabs outnumber the room, the
    /// shelf's own small window takes over (capped near half the strip,
    /// the same dead-drag wheel rule as the film), so the notes region
    /// below never disappears. The chevron folds the whole shelf back
    /// down to its single header line for a pass where the tabs are
    /// furniture you'd rather not see.
    fn bookmark_shelf(&mut self, ui: &mut Ui) {
        let opening: bool = self.flags_shelf_open;
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            let title = format!(
                "{} 🔖 Bookmarks · {}",
                if opening { "▾" } else { "▸" },
                self.flags.len()
            );
            if ui
                .add(egui::Button::new(
                    egui::RichText::new(title)
                        .strong()
                        .color(crate::theme::CHAPTER_MARK),
                ))
                .clicked()
            {
                self.flags_shelf_open = !opening;
                ui.ctx().request_repaint();
            }
        });

        if !opening {
            return;
        }
        // the tabs' own window: grows with the tabs, capped near half the
        // strip so a shelf of tall tabs can never swallow the notes
        let cap = (ui.available_height() * 0.5).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("bookmark-shelf")
            .auto_shrink([false, true])
            .max_height(cap)
            .scroll_source(egui::containers::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: egui::containers::scroll_area::DragScroll::Never,
                mouse_wheel: true,
            })
            .show(ui, |ui| {
                ui.add_space(2.0);
                for flag in self.flags.clone() {
                    self.sidebar_flag(ui, &flag);
                }
                ui.add_space(4.0);
            });
    }

    /// One sidebar bookmark tab: THE tab - the same paper as the page's,
    /// fallen over flat (the post-its' rule: sidebar tiles are the desk
    /// object, pinned to the strip). Colored tip at the west end toward the
    /// spine, same frost, crease, tongue shadow and per-tab wobble; the
    /// title lies down with it and reads left-to-right upright, 14pt Rock
    /// Salt like every other ink in the strip — the ink never shrinks: a
    /// long title wraps onto extra lines and the slip grows taller to
    /// hold them, the strip's law everywhere else. Pencil & bin ride the
    /// hover; the pencil opens the same inline editor on the tab's page.
    fn sidebar_flag(&mut self, ui: &mut Ui, flag: &Flag) {
        let w = (ui.available_width() - 8.0).max(120.0);
        let editing = self.editing.as_ref().map(|e| e.id == flag.id).unwrap_or(false);

        // the title at full height first: its lines decide the slip's
        // thickness — the strip's ink keeps its size, the paper grows
        let empty = flag.label.trim().is_empty();
        let title = if empty {
            "untitled".to_string()
        } else {
            flag.label.trim().to_string()
        };
        let font = crate::theme::note_font();

        // the tab lying down: a quarter-turn of the page object, tip west,
        // at the book's own proportions with 50% more runway: the ink is
        // left-aligned, starting at the tongue and running downstream.
        let ribbon0 = 24.0;
        let body_len = ribbon0 * 3.5 * 1.5;
        let tip_len = body_len * 0.34;
        let max_len = body_len - 16.0;
        let lines = wrap_ink(ui, &title, &font, max_len);
        let n = lines.len().max(1) as f32;
        // the slip's thickness: a first line rides the same 24pt slip as
        // ever; every extra line of full-height ink adds 16pt of paper
        let ribbon = (ribbon0).max(22.0 + (n - 1.0) * 16.0);
        let h = ribbon + 10.0; // the row hugs the slip
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), egui::Sense::click());
        let pivot = pos2(rect.left() + tip_len, rect.center().y);
        // the same per-tab wobble as on the page, folded into the fall;
        // ink stays upright (as on the page, ink never wobbles)
        let wobble = (str_hash01(&flag.id) * 2.0 - 1.0) * 0.038;
        let lay = -std::f32::consts::FRAC_PI_2 + wobble;
        paint_tab(ui, flag, pivot, ribbon, body_len, tip_len, lay, false, true, 0.0);

        let r_lay = egui::emath::Rot2::from_angle(lay);
        let ink = if empty {
            Color32::from_rgba_unmultiplied(62, 64, 70, 170)
        } else {
            Color32::from_rgb(56, 58, 64)
        };
        // each line rides the slip at full height, extra lines stacked
        // across the paper with the block centered on it, first line on top
        for (k, line) in lines.into_iter().enumerate() {
            let g = ui
                .painter()
                .layout_no_wrap(line.clone(), font.clone(), Color32::TRANSPARENT);
            let cross = ((n - 1.0) * 0.5 - k as f32) * 16.0;
            let anchor = pivot + r_lay * vec2(cross, 8.0 + g.size().x * 0.5);
            paint_text_rotated(ui, anchor, 0.0, &line, font.clone(), max_len, ink);
        }

        // the page chip: small print at the slip's far end, over the frost
        ui.painter().text(
            pos2(rect.left() + tip_len + body_len - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            format!("p. {}", flag.page),
            FontId::proportional(9.0),
            Color32::from_rgba_unmultiplied(58, 60, 66, 180),
        );
        if editing {
            let ring = Rect::from_min_max(
                pos2(rect.left() - 2.0, rect.center().y - ribbon * 0.5 - 2.0),
                pos2(rect.left() + tip_len + body_len + 4.0, rect.center().y + ribbon * 0.5 + 2.0),
            );
            ui.painter().rect_stroke(
                ring,
                CornerRadius::same(4),
                Stroke::new(1.2, crate::theme::CHAPTER_MARK),
                egui::StrokeKind::Outside,
            );
        }

        // pencil & bin ride the pointer hover, over the tab's far end
        let mut used_button = false;
        if ui.rect_contains_pointer(rect) {
            if ui
                .put(
                    Rect::from_min_size(pos2(rect.right() - 30.0, rect.min.y), vec2(24.0, h)),
                    egui::Button::new("🗑").small(),
                )
                .clicked()
            {
                self.delete_flag(&flag.id);
                used_button = true;
            }
            if ui
                .put(
                    Rect::from_min_size(pos2(rect.right() - 58.0, rect.min.y), vec2(24.0, h)),
                    egui::Button::new("✎").small(),
                )
                .clicked()
            {
                // renaming from the strip takes you to the tab, where the
                // same inline editor opens as on the page
                self.go_to_page(flag.page);
                self.editing = Some(EditingNote::fresh(flag.id.clone(), flag.label.clone()));
                used_button = true;
            }
        }
        if resp.clicked() && !used_button {
            self.go_to_page(flag.page);
        }
    }

    /// Temporary scroll diagnosis, on with MARGINAL_SCROLL_TRACE=1;
    /// prints to stderr, to be removed once the glide is proven.
    fn scroll_trace(&self, msg: String) {
        #[cfg(debug_assertions)]
        if std::env::var("MARGINAL_SCROLL_TRACE").as_deref() == Ok("1") {
            eprintln!("[scroll-trace] {msg}");
        }
        #[cfg(not(debug_assertions))]
        let _ = msg;
    }

    /// A newborn's one wish: the strip glides so the tile rides as close to
    /// the middle of the film as the list allows — at its edges (a fresh
    /// page-1 note, the book's end) the scroll simply clamps. Consumed at
    /// first sight; a closed strip means the wish is never made.
    fn wish_centered(&mut self, ui: &mut Ui, id: &str, tile: Rect) {
        if self.strip_focus.as_deref() == Some(id) {
            self.scroll_trace(format!(
                "wish matched: tile={:?} clip={:?}",
                tile,
                ui.clip_rect()
            ));
            ui.scroll_to_rect(tile, Some(egui::Align::Center));
            self.strip_focus = None;
        }
    }

    /// One sidebar post-it: the same paper tile code path as the desk,
    /// width pinned to the strip (height flows from the ink).
    fn sidebar_postit(&mut self, ui: &mut Ui, ann: &Annotation, tile_w: f32) {
        let pad = crate::theme::NOTE_PAD;
        let w = tile_w.max(60.0);
        let text_w = w - 2.0 * pad;

        let card_fill = paler(note_color_parts(&ann.color), 0.22);
        let grain = self.ensure_grain(ui.ctx(), card_fill);
        let shadow = self.ensure_shadow(ui.ctx());
        let painter = ui.painter().clone();

        // the typed excerpt slip above the handwriting: what the words
        // said — the FULL passage, typewriter ink
        let span_quote = match &ann.anchor {
            crate::model::Anchor::TextPin { span, .. }
            | crate::model::Anchor::TextMargin { span } => Some(span.quote.trim()),
            _ => None,
        };
        let excerpt = span_quote
            .filter(|q| !q.is_empty())
            .map(|q| {
                crate::theme::layout_typewriter(ui, q, w - pad - 18.0, Color32::from_rgb(72, 62, 52))
            });
        let excerpt_h = excerpt
            .as_ref()
            .map(|g| g.size().y + 7.0) // the slip and its hairline
            .unwrap_or(0.0);

        // height from the ink, exactly like the desk resolves it
        let ink_h = if ann.body.trim().is_empty() {
            2.0 * pad + crate::theme::note_font().size * 2.0
        } else {
            crate::theme::layout_note(ui, ann.body.as_str(), text_w, Color32::TRANSPARENT)
                .size()
                .y
                + 2.0 * pad
        };
        let h = (ink_h + excerpt_h).max(46.0);

        let (rect, _resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        self.wish_centered(ui, &ann.id, rect);
        let card = rect.intersect(rect.expand(0.0)); // full row = card

        paint_paper(&painter, card, egui::util::hash(ann.id.clone()), card_fill, &grain, &shadow, false);

        // the excerpt slip: typewriter ink, hairline under; the whole
        // passage is on the tile
        if let Some(g) = &excerpt {
            let at = card.min + vec2(pad + 14.0, pad - 2.0);
            painter.galley(at, g.clone(), Color32::TRANSPARENT);
            let hr_y = at.y + g.size().y + 3.0;
            painter.rect_filled(
                Rect::from_min_max(pos2(card.left() + pad, hr_y), pos2(card.right() - pad, hr_y + 1.0)),
                CornerRadius::same(1),
                Color32::from_black_alpha(40),
            );
            // the handwriting starts under the slip
        }

        // text (wobble keeps the hand-placed feel, as on the desk)
        if ann.body.trim().is_empty() {
            painter.text(
                egui::Rect::from_min_max(
                    card.left_top() + vec2(0.0, excerpt_h),
                    card.right_bottom(),
                )
                .center(),
                Align2::CENTER_CENTER,
                "empty note",
                FontId::proportional(11.0),
                Color32::from_rgb(120, 120, 120),
            );
        } else {
            let g = crate::theme::layout_note(ui, ann.body.as_str(), text_w, Color32::from_rgb(40, 40, 40));
            let wob = vec2(
                (egui::util::hash((ann.id.clone(), "ix")) % 7) as f32 - 3.0,
                (egui::util::hash((ann.id.clone(), "iy")) % 7) as f32 - 3.0,
            );
            painter.galley(
                card.min + vec2(pad, pad) + vec2(0.0, excerpt_h) + wob,
                g,
                Color32::from_rgb(40, 40, 40),
            );
        }

        // red pin dot, top-left, so the row announces itself as a post-it
        painter.circle_filled(pos2(card.left() + pad * 0.55, card.top() + pad * 0.55), 4.0, crate::theme::PIN_RED);

        // click → jump to the note's page
        let resp = ui.interact(
            rect,
            egui::Id::unique(("sidebar-postit", ann.id.clone())),
            Sense::click(),
        );
        self.note_context_menu(ann, &resp);
        if resp.clicked() {
            self.go_to_page(ann.page);
        }
    }

    /// A link note's tile: the linked page itself at its true aspect on a
    /// neutral photo-mat — the words' slip above when the note married
    /// text, the caption beneath. Never the note's own color: the page is
    /// the note.
    fn sidebar_ext_link(&mut self, ui: &mut Ui, ann: &Annotation, tile_w: f32) {
        let pad = crate::theme::NOTE_PAD;
        let w = tile_w.max(60.0);
        let text_w = w - 2.0 * pad;
        let painter = ui.painter().clone();

        let mat = [247u8, 243, 235];
        let grain = self.ensure_grain(ui.ctx(), mat);
        let shadow = self.ensure_shadow(ui.ctx());

        let span_quote = match &ann.anchor {
            crate::model::Anchor::ExtTextPin { span, .. } => Some(span.quote.trim()),
            _ => None,
        };
        let excerpt = span_quote
            .filter(|q| !q.is_empty())
            .map(|q| {
                crate::theme::layout_typewriter(ui, q, text_w - 10.0, Color32::from_rgb(72, 62, 52))
            });
        let slip_top = pad - 1.0;
        let excerpt_h = excerpt
            .as_ref()
            .map(|g| slip_top + g.size().y + 3.0) // from the tile's top edge
            .unwrap_or(0.0);

        let (fp, tpage, web_url, web_pull) = match ann.anchor.ext_target() {
            Some(LinkTarget::Page { book, page }) => {
                (Some(book.clone()), *page, None, WebPull::Image)
            }
            Some(LinkTarget::Image { url }) => (None, 0, Some(url.clone()), WebPull::Image),
            Some(LinkTarget::WebPage { url }) => (None, 0, Some(url.clone()), WebPull::Page),
            _ => (None, 0, None, WebPull::Image),
        };
        let mut title: Option<String> = None;
        if let Some(fp) = &fp {
            title = self.linked_book(fp).map(|b| b.title);
        }
        // the tile's strip: the destination's name — a page of a book, or
        // the host behind a pasted picture or web page
        let label = match ann.anchor.ext_target() {
            Some(LinkTarget::Page { page, .. }) => format!(
                "→ {} · p. {}",
                title.clone().unwrap_or_else(|| "missing book".into()),
                page
            ),
            Some(LinkTarget::Image { url }) | Some(LinkTarget::WebPage { url }) => {
                format!("→ 🌐 {}", crate::webimage::host_of(url))
            }
            Some(other) => crate::links::describe(other),
            None => "→ ?".into(),
        };

        let tex = if let Some(url) = &web_url {
            match web_pull {
                WebPull::Page => Some(self.webpage_tex(ui.ctx(), url)),
                WebPull::Image => self.webimage_for(ui.ctx(), url, WebPull::Image),
            }
        } else {
            match &fp {
                Some(fp) => self.thumb_for(fp, tpage, THUMB_CARD_Q),
                None => None,
            }
        };
        let default_aspect = if web_pull == WebPull::Page && web_url.is_some() {
            9.0 / 16.0
        } else if web_url.is_some() {
            0.75
        } else {
            1.414
        };
        let aspect = tex
            .as_ref()
            .map(|t| t.size_vec2().y / t.size_vec2().x)
            .unwrap_or(default_aspect);
        let photo_w = text_w - 12.0;
        let strip_h = 18.0;
        let photo_h = photo_w * aspect;
        let cap = if ann.body.trim().is_empty() {
            None
        } else {
            // the ink bakes dark NOW: egui's galley fallback fires only on
            // PLACEHOLDER, never on a transparent galley — a caption baked
            // transparent here painted invisible (the desk's chit bakes and
            // shows; the strip showed blank space)
            Some(crate::theme::layout_note(
                ui,
                ann.body.as_str(),
                text_w,
                Color32::from_rgb(40, 40, 40),
            ))
        };
        let cap_h = cap.as_ref().map(|g| g.size().y + 2.0 * pad).unwrap_or(0.0);
        let h = excerpt_h + photo_h + strip_h + cap_h + 12.0;

        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        self.wish_centered(ui, &ann.id, rect);
        paint_paper(&painter, rect, egui::util::hash(ann.id.clone()), mat, &grain, &shadow, false);

        // the words' slip, typewriter ink on the mat
        if let Some(g) = &excerpt {
            let at = rect.min + vec2(pad + 5.0, pad - 1.0);
            painter.galley(at, g.clone(), Color32::TRANSPARENT);
            let hr_y = at.y + g.size().y + 2.0;
            painter.rect_filled(
                Rect::from_min_max(pos2(rect.left() + pad, hr_y), pos2(rect.right() - pad, hr_y + 1.0)),
                CornerRadius::same(1),
                Color32::from_black_alpha(38),
            );
        }

        // the linked page itself, laid on the mat; its strip rides below
        let photo = Rect::from_min_size(
            pos2(rect.left() + 6.0 + (text_w - photo_w) * 0.5, rect.top() + excerpt_h + 3.0),
            vec2(photo_w, photo_h),
        );
        let label_ink = if (fp.is_some() && title.is_none())
            || (web_pull == WebPull::Image
                && web_url.as_ref().is_some_and(|u| self.webimage_failed_at(u)))
        {
            Color32::from_rgb(232, 120, 110)
        } else {
            Color32::from_rgb(216, 210, 200)
        };
        paint_page_photo(
            &painter,
            None,
            tex.as_ref(),
            photo,
            tilt_angle_for(ann.id.clone()),
            false,
            &label,
            label_ink,
            strip_h,
        );

        // the caption beneath the strip
        if let Some(g) = &cap {
            let wob = vec2(
                (egui::util::hash((ann.id.clone(), "ix")) % 7) as f32 - 3.0,
                (egui::util::hash((ann.id.clone(), "iy")) % 7) as f32 - 3.0,
            );
            painter.galley(
                rect.min + vec2(pad, excerpt_h + photo_h + strip_h + 7.0) + wob,
                g.clone(),
                Color32::from_rgb(40, 40, 40),
            );
        }

        // click → jump to the linked page (through books if needed)
        let resp = ui.interact(
            rect,
            egui::Id::unique(("sidebar-ext", ann.id.clone())),
            Sense::click(),
        );
        self.note_context_menu(ann, &resp);
        if resp.clicked() {
            if let Some(t) = ann.anchor.ext_target() {
                self.navigate_target(t.clone());
            }
        }
    }

    /// The strip's foot: link notes anywhere in the library pointing AT
    /// this book — small tilted photos of their source pages, clicking
    /// returns to each one. The index of the clones the pages already show.
    fn notes_pointed_here(&mut self, ui: &mut Ui) {
        if self.incoming.is_empty() {
            return;
        }
        ui.separator();
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Pointed here").strong());
        let mut rows: Vec<(u32, crate::store::IncomingExt)> = Vec::new();
        for (p, v) in &self.incoming {
            for r in v {
                rows.push((*p, r.clone()));
            }
        }
        rows.sort_by_key(|(p, r)| (*p, r.from_page));
        for (dest_page, inc) in rows {
            let row_w = ui.available_width();
            let thumb_w = 52.0;
            let tex = self.thumb_for(&inc.src_book_fp, inc.from_page, THUMB_CARD_Q);
            let aspect = tex
                .as_ref()
                .map(|t| t.size_vec2().y / t.size_vec2().x)
                .unwrap_or(1.414);
            let th = thumb_w * aspect;
            let (rect, _) = ui.allocate_exact_size(vec2(row_w, th + 10.0), Sense::click());
            let photo = Rect::from_min_size(rect.min + vec2(10.0, 5.0), vec2(thumb_w, th));
            paint_page_photo(
                &ui.painter().clone(),
                None,
                tex.as_ref(),
                photo,
                tilt_angle_for(inc.src_note_id.clone()),
                false,
                "",
                Color32::TRANSPARENT,
                0.0,
            );
            ui.painter().text(
                pos2(photo.right() + 12.0, rect.min.y + 12.0),
                Align2::LEFT_TOP,
                format!("← {} · p. {}", inc.src_book_title, inc.from_page),
                FontId::proportional(11.5),
                Color32::from_rgb(62, 54, 45),
            );
            ui.painter().text(
                pos2(photo.right() + 12.0, rect.min.y + 28.0),
                Align2::LEFT_TOP,
                format!("on p. {} of this book", dest_page),
                FontId::proportional(10.0),
                Color32::from_rgb(122, 114, 102),
            );
            let resp = ui.interact(
                rect,
                egui::Id::unique(("pointed", inc.src_note_id.clone())),
                Sense::click(),
            );
            let tip = if inc.quote.is_empty() {
                format!("click to return to p. {}", inc.from_page)
            } else {
                format!("\u{201c}{}\u{201d}\n\nclick to return to p. {}", inc.quote, inc.from_page)
            };
            resp.clone().on_hover_text(tip);
            if resp.clicked() {
                self.jump_to_source(&inc.src_book_fp, inc.from_page);
            }
        }
        ui.add_space(10.0);
    }

    /// One connection row under a sidebar note: where the link goes —
    /// click jumps (even across books / to URLs), ✕ removes just the link.
    fn sidebar_link_row(&mut self, ui: &mut Ui, link_id: &str, target: &LinkTarget) {
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let label = egui::RichText::new(links::describe(target)).weak();
            if ui
                .button(label)
                .on_hover_text("go to the linked entity")
                .clicked()
            {
                self.navigate_target(target.clone());
            }
            if ui
                .small_button("✕")
                .on_hover_text("remove this link")
                .clicked()
            {
                crate::store::with_store(&self.store, |s| s.delete_link(link_id)).ok();
                ui.ctx().request_repaint();
            }
        });
    }

    fn sidebar_margin(&mut self, ui: &mut Ui, ann: &Annotation, tile_w: f32) {
        let chalk = crate::theme::NOTE_CHALK;
        let w = tile_w.max(60.0);
        // the typed excerpt slip on the charcoal tile, chalk-white — the
        // FULL passage, no clipping
        let span_quote = match &ann.anchor {
            crate::model::Anchor::TextPin { span, .. }
            | crate::model::Anchor::TextMargin { span } => Some(span.quote.trim()),
            _ => None,
        };
        let excerpt = span_quote
            .filter(|q| !q.is_empty())
            .map(|q| crate::theme::layout_typewriter(ui, q, w - 20.0, chalk));
        let excerpt_h = excerpt
            .as_ref()
            .map(|g| g.size().y + 6.0)
            .unwrap_or(0.0);

        let ink_h = if ann.body.trim().is_empty() {
            42.0
        } else {
            crate::theme::layout_note(ui, ann.body.as_str(), w - 12.0, chalk)
                .size()
                .y
                + 8.0
        };
        let h = (ink_h + excerpt_h).max(42.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        self.wish_centered(ui, &ann.id, rect);

        // the excerpt slip and its hairline, then the handwriting beneath.
        // No hover widget: the whole passage is right there on the tile.
        if let Some(g) = &excerpt {
            let at = rect.min + vec2(14.0, 2.0);
            ui.painter().galley(at, g.clone(), Color32::TRANSPARENT);
            let hr_y = at.y + g.size().y + 2.0;
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(rect.left() + 6.0, hr_y), pos2(rect.right() - 6.0, hr_y + 1.0)),
                CornerRadius::same(1),
                Color32::from_white_alpha(38),
            );
        }

        let g = crate::theme::layout_note(ui, ann.body.as_str(), w - 12.0, chalk);
        ui.painter().galley(rect.min + vec2(6.0, 4.0 + excerpt_h), g, chalk);

        // the colored anchor dot hints the thread color on the desk
        ui.painter()
            .circle_filled(pos2(rect.left() + 2.0, rect.top() + 8.0 + excerpt_h), 3.0, note_color_ui(&ann.color));

        let resp = ui.interact(
            rect,
            egui::Id::unique(("sidebar-margin", ann.id.clone())),
            Sense::click(),
        );
        self.note_context_menu(ann, &resp);
        if resp.clicked() {
            self.go_to_page(ann.page);
        }
    }

    // ==================================================================
    // External-page picker
    // ==================================================================

    /// The target picker for an external-page note. Left: the chosen page
    /// rendered live (a throwaway thread; a fill ring while it works).
    /// Right: the searchable library, then the page stepper. Confirming
    /// births the note with the words/pin it came armed with — or, in edit
    /// mode, only moves an existing note's target.
    fn draw_link_picker(&mut self, ui: &mut Ui) {
        let Some(mut pick) = self.link_pick.take() else { return };
        let mut open = true;
        let mut cancelled = false;
        let mut confirmed = false;

        egui::Window::new(
            egui::RichText::new(match pick.arm {
                PickArm::Page if pick.edit.is_some() => "Change target page",
                PickArm::Image if pick.edit.is_some() => "Change target image",
                PickArm::WebPage if pick.edit.is_some() => "Change target page (web)",
                PickArm::Image => "Link a web image",
                PickArm::WebPage => "Link a web page",
                PickArm::Page => "Link to a page",
            })
            .strong(),
        )
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                // ---------- the live preview of the target page ----------
                ui.vertical(|ui| {
                    let pw = 300.0;
                    let ph = 408.0;
                    let (pr, _) = ui.allocate_exact_size(vec2(pw, ph), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(pr, 4.0, Color32::from_rgb(28, 26, 24));
                    if pick.arm != PickArm::Page {
                        // the pasted address's own preview: its texture once
                        // the store or the wire produces it (a page's fetch
                        // fishes its card image out of the site's HTML)
                        let pull = match pick.arm {
                            PickArm::WebPage => WebPull::Page,
                            _ => WebPull::Image,
                        };
                        let paste_hint = match pick.arm {
                            PickArm::WebPage => "paste a page's address",
                            _ => "paste a link to a picture",
                        };
                        match crate::webimage::normalize(&pick.url) {
                            None => {
                                ui.painter().text(
                                    pr.center(),
                                    Align2::CENTER_CENTER,
                                    paste_hint,
                                    FontId::proportional(12.0),
                                    Color32::from_rgb(180, 170, 160),
                                );
                            }
                            Some(url) => {
                                if pick.url != url {
                                    ui.painter().text(
                                        pr.center(),
                                        Align2::CENTER_CENTER,
                                        paste_hint,
                                        FontId::proportional(12.0),
                                        Color32::from_rgb(180, 170, 160),
                                    );
                                } else if let Some(tex) =
                                    self.webimage_for(ui.ctx(), &url, pull)
                                {
                                    let ts = tex.size_vec2();
                                    let s = ((pr.width() - 14.0) / ts.x)
                                        .min((pr.height() - 14.0) / ts.y);
                                    ui.painter().image(
                                        tex.id(),
                                        Rect::from_center_size(pr.center(), ts * s),
                                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                    ui.painter().text(
                                        pr.center() + vec2(0.0, pr.height() * 0.5 - 30.0),
                                        Align2::CENTER_CENTER,
                                        format!("🌐 {}", crate::webimage::host_of(&url)),
                                        FontId::proportional(11.0),
                                        Color32::from_rgb(180, 170, 160),
                                    );
                                } else if self.webimage_failed_at(&url) {
                                    if pull == WebPull::Page {
                                        // no card, or a dead address: the note
                                        // still lands — wearing the uniform
                                        let tex = self.generic_page_tex(ui.ctx());
                                        let ts = tex.size_vec2();
                                        let s = ((pr.width() - 14.0) / ts.x)
                                            .min((pr.height() - 14.0) / ts.y);
                                        ui.painter().image(
                                            tex.id(),
                                            Rect::from_center_size(pr.center() - vec2(0.0, 14.0), ts * s * 0.9),
                                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                            Color32::WHITE,
                                        );
                                        ui.painter().text(
                                            pr.center() + vec2(0.0, pr.height() * 0.5 - 44.0),
                                            Align2::CENTER_CENTER,
                                            "no card image — it will wear the generic",
                                            FontId::proportional(11.0),
                                            Color32::from_rgb(180, 170, 160),
                                        );
                                    } else {
                                        ui.painter().text(
                                            pos2(pr.center().x, pr.center().y - 12.0),
                                            Align2::CENTER_CENTER,
                                            "could not fetch that picture",
                                            FontId::proportional(12.0),
                                            Color32::from_rgb(180, 170, 160),
                                        );
                                    }
                                    let btn = egui::Button::new("↻ try again").small();
                                    if ui
                                        .put(
                                            Rect::from_center_size(
                                                pr.center() + vec2(0.0, 18.0),
                                                vec2(96.0, 22.0),
                                            ),
                                            btn,
                                        )
                                        .clicked()
                                    {
                                        self.retry_webimage(&url);
                                    }
                                } else {
                                    // in flight: a patient fill ring (pages
                                    // fish two downloads, so they may run long)
                                    let budget = if pull == WebPull::Page { 12.0 } else { 4.0 };
                                    let started = pick
                                        .web_asked
                                        .as_ref()
                                        .and_then(|(u, at)| (u == &url).then_some(*at))
                                        .unwrap_or_else(std::time::Instant::now);
                                    let frac = (started.elapsed().as_secs_f32() / budget).min(0.9);
                                    ui.ctx()
                                        .request_repaint_after(std::time::Duration::from_millis(60));
                                    paint_fill_ring(
                                        ui.painter(),
                                        pr.center(),
                                        14.0,
                                        frac,
                                        Color32::from_black_alpha(60),
                                        Color32::from_rgb(120, 150, 180),
                                    );
                                }
                            }
                        }
                    } else {
                    match (&pick.preview_asked, &pick.book) {
                        (Some((fp, page, started)), _) => {
                            if self.thumb_failed_at(fp, *page, THUMB_PREVIEW_Q) {
                                ui.painter().text(
                                    pos2(pr.center().x, pr.center().y - 12.0),
                                    Align2::CENTER_CENTER,
                                    "could not render that page",
                                    FontId::proportional(12.0),
                                    Color32::from_rgb(180, 170, 160),
                                );
                                let btn = egui::Button::new("↻ try again").small();
                                if ui
                                    .put(
                                        Rect::from_center_size(
                                            pr.center() + vec2(0.0, 18.0),
                                            vec2(90.0, 22.0),
                                        ),
                                        btn,
                                    )
                                    .clicked()
                                {
                                    self.retry_thumb(fp, *page, THUMB_PREVIEW_Q);
                                    pick.preview_asked = None;
                                }
                            } else if !self.paint_thumb(
                                ui,
                                fp,
                                *page,
                                THUMB_PREVIEW_Q,
                                pr.shrink(7.0),
                            ) {
                                let frac =
                                    (started.elapsed().as_secs_f32() / 2.5).min(0.9);
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
                                paint_fill_ring(
                                    ui.painter(),
                                    pr.center(),
                                    14.0,
                                    frac,
                                    Color32::from_black_alpha(60),
                                    Color32::from_rgb(120, 150, 180),
                                );
                            }
                        }
                        (None, Some(b)) => {
                            ui.painter().text(
                                pr.center(),
                                Align2::CENTER_CENTER,
                                format!("{} · p. {} opens here", b.title, pick.page),
                                FontId::proportional(12.0),
                                Color32::from_rgb(180, 170, 160),
                            );
                        }
                        (None, None) => {
                            ui.painter().text(
                                pr.center(),
                                Align2::CENTER_CENTER,
                                "pick a book to see its page",
                                FontId::proportional(12.0),
                                Color32::from_rgb(180, 170, 160),
                            );
                        }
                    }
                    }
                });

                // ---------- the library column, or the paste field ----------
                ui.vertical(|ui| {
                    ui.set_min_width(320.0);
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut pick.arm, PickArm::Page, "→ A page");
                        ui.radio_value(&mut pick.arm, PickArm::Image, "→ A web image");
                        ui.radio_value(&mut pick.arm, PickArm::WebPage, "→ A web page");
                    });
                    ui.separator();
                    if pick.arm != PickArm::Page {
                        ui.horizontal(|ui| {
                            ui.label("address");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut pick.url)
                                        .hint_text(match pick.arm {
                                            PickArm::WebPage => "https://…  paste a page's address",
                                            _ => "https://…  paste a link to a picture",
                                        })
                                        .desired_width(255.0),
                                )
                                .changed()
                            {
                                pick.web_asked = None;
                            }
                        });
                        ui.add_space(180.0);
                        ui.weak(match pick.arm {
                            PickArm::WebPage => {
                                "the page's card image lands here like a photo — pages \
                                 without one wear a generic picture"
                            }
                            _ => {
                                "the picture lands here like a page photo — pasted in, \
                                 remembered forever"
                            }
                        });
                    } else {
                    ui.horizontal(|ui| {
                        ui.label("search");
                        ui.text_edit_singleline(&mut pick.search);
                    });
                    let search = pick.search.to_lowercase();
                    let books: Vec<&crate::model::BookMeta> = pick
                        .all_books
                        .iter()
                        .filter(|b| {
                            search.is_empty()
                                || b.title.to_lowercase().contains(&search)
                                || b.author
                                    .as_ref()
                                    .is_some_and(|a| a.to_lowercase().contains(&search))
                        })
                        .collect();
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            if books.is_empty() {
                                ui.weak("no books match");
                            }
                            for b in books {
                                let title_only = pick
                                    .book
                                    .as_ref()
                                    .map(|c| c.id == b.id)
                                    .unwrap_or(false);
                                let n = b.page_count.unwrap_or(0);
                                let label = match b.author.as_deref() {
                                    Some(a) if !a.is_empty() => {
                                        format!("{} — {}   ·   {} pages", b.title, a, n)
                                    }
                                    _ => format!("{}   ·   {} pages", b.title, n),
                                };
                                if ui
                                    .selectable_label(title_only, &label)
                                    .clicked()
                                {
                                    let next = pick
                                        .book
                                        .as_ref()
                                        .map(|c| c.id)
                                        != Some(b.id);
                                    if next {
                                        pick.book = Some(b.clone());
                                        if pick.page > b.page_count.unwrap_or(1).max(1) {
                                            pick.page = 1;
                                        }
                                        pick.preview_asked = None;
                                    }
                                }
                            }
                        });

                    ui.separator();
                    ui.horizontal(|ui| {
                        let n = pick
                            .book
                            .as_ref()
                            .map(|b| b.page_count.unwrap_or(1).max(1))
                            .unwrap_or(1);
                        if ui.button("− 10").clicked() {
                            pick.page = pick.page.saturating_sub(10).max(1);
                        }
                        if ui.button("−").clicked() {
                            pick.page = pick.page.saturating_sub(1).max(1);
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut pick.page)
                                    .range(1..=n)
                                    .suffix(" of ".to_string() + &n.to_string()),
                            )
                            .changed()
                        {
                            pick.preview_asked = None;
                        }
                        if ui.button("+").clicked() {
                            pick.page = (pick.page + 1).min(n);
                            pick.preview_asked = None;
                        }
                        if ui.button("+ 10").clicked() {
                            pick.page = (pick.page + 10).min(n);
                            pick.preview_asked = None;
                        }
                    });
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let armed_ok = if pick.arm == PickArm::Page {
                            pick.book.is_some()
                        } else {
                            crate::webimage::normalize(&pick.url).is_some()
                        };
                        let go = egui::RichText::new(if pick.edit.is_some() {
                            "Relink"
                        } else if pick.arm != PickArm::Page {
                            "Place it"
                        } else {
                            "Link it"
                        })
                        .strong();
                        if ui
                            .add_enabled(armed_ok, egui::Button::new(go))
                            .clicked()
                        {
                            confirmed = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancelled = true;
                        }
                    });
                });
            });
        });

        // the (book, page) ask for the preview render, once it settles.
        // A failed ask leaves its state alone — the ↻ button in the pane
        // clears it and the very next pass re-arms the render.
        if pick.arm == PickArm::Page {
            if let Some(b) = &pick.book {
                let want = (b.fingerprint.clone(), pick.page);
                let need_ask = match &pick.preview_asked {
                    None => true,
                    Some((fp, page, _)) => fp != &want.0 || page != &want.1,
                };
                if need_ask && !self.thumb_failed_at(&want.0, want.1, THUMB_PREVIEW_Q) {
                    self.thumb_for(&want.0, want.1, THUMB_PREVIEW_Q);
                    pick.preview_asked = Some((want.0, want.1, std::time::Instant::now()));
                }
            }
        } else {
            // the paste's own fetch: warm it the moment the address is a
            // valid one — the preview above rides the same call
            if let Some(url) = crate::webimage::normalize(&pick.url) {
                if !self.webimage_failed_at(&url) {
                    let pull = match pick.arm {
                        PickArm::WebPage => WebPull::Page,
                        _ => WebPull::Image,
                    };
                    self.webimage_for(ui.ctx(), &url, pull);
                    if pick.web_asked.as_ref().map(|(u, _)| u != &url).unwrap_or(true) {
                        pick.web_asked = Some((url, std::time::Instant::now()));
                    }
                }
            }
        }

        if confirmed {
            let target = match pick.arm {
                // a pasted picture: its normalized address is the target
                PickArm::Image => {
                    crate::webimage::normalize(&pick.url).map(|url| LinkTarget::Image { url })
                }
                // a web page: same shape, different plumbing (the desk
                // wears its card image, or the generic uniform)
                PickArm::WebPage => {
                    crate::webimage::normalize(&pick.url).map(|url| LinkTarget::WebPage { url })
                }
                PickArm::Page => pick.book.as_ref().map(|b| crate::model::LinkTarget::Page {
                    book: b.fingerprint.clone(),
                    page: pick.page,
                }),
            };
            if let Some(target) = target {
                // consume right away — the window would swallow a flag held
                // for a frame, and the frame is exactly where it died before
                let edit = pick.edit.clone();
                self.link_pick = Some(pick);
                if edit.is_some() {
                    self.retune_ext_note(target);
                } else {
                    self.create_ext_note(target);
                }
            } else {
                // nothing valid to confirm: the picker stays open
                self.link_pick = Some(pick);
            }
        } else if open && !cancelled {
            self.link_pick = Some(pick);
        }
        // a confirmed or cancelled pick never comes back: the window is
        // gone, the note (or the retuned target) stands
    }

    fn reload_annotations(&mut self) {
        self.annotations =
            crate::store::with_store(&self.store, |s| s.annotations_for_book(self.book.id))
                .unwrap_or_default();
        self.flags =
            crate::store::with_store(&self.store, |s| s.flags_for_book(self.book.id))
                .unwrap_or_default();
        self.refresh_incoming();
    }

    /// One jump used everywhere: back to a page of the library by
    /// fingerprint — a flip when it is this book, a reader swap otherwise.
    pub(crate) fn jump_to_source(&mut self, src_fp: &str, src_page: u32) {
        if src_fp == self.book.fingerprint {
            self.go_to_page(src_page);
        } else if let Some(other) = crate::store::with_store(&self.store, |s| {
            s.book_by_fingerprint(src_fp)
        })
        .ok()
        .flatten()
        {
            self.pending_jump = Some((other.id, src_page));
        }
    }

    /// Re-derive every link note pointing into this book, bucketed by
    /// destination page. Called on open, on reload, and after every
    /// mutation that can create or move a pointer.
    fn refresh_incoming(&mut self) {
        let rows = crate::store::with_store(&self.store, |s| {
            s.incoming_ext_links(&self.book.fingerprint)
        })
        .unwrap_or_default();
        let mut map: std::collections::HashMap<u32, Vec<crate::store::IncomingExt>> =
            Default::default();
        for r in rows {
            map.entry(r.to_page).or_default().push(r);
        }
        self.incoming = map;
    }

    fn navigate_target(&mut self, target: LinkTarget) {
        match target {
            LinkTarget::Page { book, page } => {
                if book == self.book.fingerprint {
                    self.go_to_page(page);
                } else if let Some(other) =
                    crate::store::with_store(&self.store, |s| s.book_by_fingerprint(&book))
                        .ok()
                        .flatten()
                {
                    self.pending_jump = Some((other.id, page));
                }
            }
            LinkTarget::Annotation(id) => {
                let found = crate::store::with_store(&self.store, |s| {
                    for b in s.books()? {
                        let anns = s.annotations_for_book(b.id)?;
                        if let Some(a) = anns.iter().find(|a| a.id == *id) {
                            return Ok::<_, anyhow::Error>(Some((b, a.page)));
                        }
                    }
                    Ok(None)
                })
                .ok()
                .flatten();
                if let Some((b, p)) = found {
                    if b.id == self.book.id {
                        self.go_to_page(p);
                    } else {
                        self.pending_jump = Some((b.id, p));
                    }
                }
            }
            LinkTarget::Image { url } => {
                // a pasted picture's origin: the browser shows where it
                // came from (a link is a pointer, not a cage)
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
            }
            LinkTarget::WebPage { url } => {
                // the page itself: the browser is where a link lives
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
            }
            LinkTarget::Url(url) => {
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Stacking along a horizontal margin (top/bottom hangs): slide sideways
/// past neighbors, clamped to stay above/below the page's width.
fn stack_along_v(x_pin: f32, stack: &mut Vec<f32>, w_frac: f32) -> f32 {
    // clamp bounds can invert when the card is wider than the page
    // (w_frac > 1.16) — sort them so the clamp never panics.
    // NB: bound goes through a named var; `-0.08_f32.min(..)` would parse
    // as -(0.08_f32.min(..)) since unary minus binds looser than methods.
    let t = 1.08_f32 - w_frac;
    let mut x_c = (x_pin - w_frac * 0.45).clamp(t.min(-0.08), t.max(-0.08));
    for _ in 0..40 {
        if !stack.iter().any(|&ox| (ox - x_c).abs() < w_frac + 0.014) {
            break;
        }
        x_c += w_frac + 0.014;
    }
    let pushed = x_c.min(1.12 - w_frac).max(-0.18);
    stack.push(pushed);
    pushed
}

/// Stacking along a vertical margin (left/right hangs): slide downward
/// past neighbors.
fn stack_along_h(y_pin: f32, stack: &mut Vec<f32>, h_frac: f32) -> f32 {
    // clamp bounds can invert when the card is taller than the page —
    // same ordering guard as stack_along_v (see its comment)
    let t = 1.1_f32 - h_frac;
    let mut y_c = (y_pin - h_frac * 0.4).clamp(t.min(-0.16), t.max(-0.16));
    for _ in 0..40 {
        if !stack.iter().any(|&oy| (oy - y_c).abs() < h_frac + 0.012) {
            break;
        }
        y_c += h_frac + 0.012;
    }
    let pushed = y_c.min(1.12 - h_frac).max(-0.18);
    stack.push(pushed);
    pushed
}

/// Stable 0..1 pseudo-random from an id (per-note look, no shimmer).
fn hash01(v: u64) -> f32 {
    let x = egui::util::hash(v);
    ((x >> 11) as f64 / (1u64 << 53) as f64) as f32
}

/// The strip's ink law, measured: keep the font at full height, break the
/// text at its spaces into lines that fit `max`, never shrink. A single
/// word wider than the paper takes a line of its own and lets the painter's
/// safety net deal with the impossible tail.
fn wrap_ink(ui: &Ui, text: &str, font: &FontId, max: f32) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let fits = |s: &str| -> bool {
        ui.painter()
            .layout_no_wrap(s.to_string(), font.clone(), Color32::TRANSPARENT)
            .size()
            .x
            <= max
    };
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if cur.is_empty() {
            cur = word.to_string();
            continue;
        }
        let probe = format!("{cur} {word}");
        if fits(&probe) {
            cur = probe;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Nudge a 0..1 anchor fraction; wraps toward the inside at the edge, so a
/// duplicate lands beside the original instead of stacking at a clamp.
fn nudge_frac(v: f32, d: f32) -> f32 {
    let nv = v + d;
    if nv > 0.97 { (v - d).max(0.0) } else { nv }
}

/// Pages holding at least one post-it, and pages holding at least one
/// marginalium — sorted, one entry per page; drives the ruler's page dots.
fn ruler_page_marks(anns: &[Annotation]) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    let mut reds = std::collections::BTreeSet::new();
    let mut blues = std::collections::BTreeSet::new();
    let mut steels = std::collections::BTreeSet::new();
    for ann in anns {
        match ann.anchor {
            Anchor::PostIt { .. } | Anchor::TextPin { .. } => {
                reds.insert(ann.page);
            }
            Anchor::Margin { .. } | Anchor::TextMargin { .. } => {
                blues.insert(ann.page);
            }
            // external-page notes: their own steel dot, not a post-it's
            Anchor::ExtPostIt { .. } | Anchor::ExtTextPin { .. } => {
                steels.insert(ann.page);
            }
        }
    }
    (reds.into_iter().collect(), blues.into_iter().collect(), steels.into_iter().collect())
}

// ===== bookmark tabs ========================================================

/// Ribbon width in screen pt, scaling gently with the page.
fn tab_ribbon_w(page_w: f32) -> f32 {
    (page_w * 0.030).clamp(13.0, 26.0)
}

/// On-page body length (the frosted part below the edge).
fn tab_body_len(page_h: f32) -> f32 {
    (page_h * 0.075).clamp(40.0, 96.0)
}

/// Overhang above the edge — the part a closed book shows.
fn tab_tip_len(body: f32) -> f32 {
    (body * 0.34).clamp(12.0, 30.0)
}

/// Deterministic 0..1 from a string id (tiny fnv, for per-tab tilt).
fn str_hash01(s: &str) -> f32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    hash01(h as u64)
}

/// Station of tab k (0 = the page's primary tab) along a sheet's top
/// edge: the page's precise address — (page-1)/(count-1), the same math
/// as the ruler — with siblings hugging right in tiny steps; the far
/// ends nudge inward just enough to keep the whole tab on the sheet.
fn flag_station_x(page: u32, page_count: u32, sheet_w: f32, cw: f32, k: usize) -> f32 {
    let count = page_count.max(1) as f32;
    let addr = if page_count <= 1 {
        0.5
    } else {
        (page as f32 - 1.0) / (count - 1.0)
    };
    let step = (cw + 3.0) / sheet_w; // the sibling's tiny gap
    let pad = (cw * 0.5 + 1.0) / sheet_w;
    (addr + step * k as f32).clamp(pad, 1.0 - pad)
}

/// Dedup rule for render requests: `pending_q` is already in flight,
/// Merge a new wish into the waiting queue: one entry per page, the
/// highest quality wins (upgrades take, downgrades never erase a queued
/// wish), fresh pages append in arrival order.
fn merge_wish(waiting: &mut Vec<(u32, u32)>, page: u32, quality: u32) {
    match waiting.iter_mut().find(|(p, _)| *p == page) {
        Some(entry) => {
            if entry.1 < quality {
                entry.1 = quality;
            }
        }
        None => waiting.push((page, quality)),
    }
}

/// Which waiting wish to send next: the first for a page on screen, else
/// the oldest. Wishes for pages flipped past drain only when nothing
/// visible wants work — and nothing visible ever queues behind them.
fn next_waiting_index(waiting: &[(u32, u32)], visible: &[u32]) -> Option<usize> {
    if waiting.is_empty() {
        return None;
    }
    waiting
        .iter()
        .position(|(p, _)| visible.contains(p))
        .or(Some(0))
}

/// Quiet window before a failed page is asked again: 4s doubling with
/// each consecutive failure, capped at 30s. A success clears the memory;
/// the error toast's ↻ button clears every window at once.
fn retry_backoff(n: u32) -> std::time::Duration {
    std::time::Duration::from_secs_f32((4.0 * 2f32.powi(n.min(4) as i32)).min(30.0))
}

#[cfg(test)]
mod render_queue_tests {
    use super::*;

    #[test]
    fn visible_pages_jump_the_queue() {
        let waiting = vec![(40, 1750), (41, 1750), (3, 520)];
        // the page in view is picked immediately…
        assert_eq!(next_waiting_index(&waiting, &[3]), Some(2));
        assert_eq!(next_waiting_index(&waiting, &[41]), Some(1));
        // …nothing visible: the oldest wish drains, never blocks
        assert_eq!(next_waiting_index(&waiting, &[7]), Some(0));
        assert_eq!(next_waiting_index(&[], &[1]), None);
    }
}

#[cfg(test)]
mod retry_backoff_tests {
    use super::*;
    #[test]
    fn doubles_then_caps() {
        assert_eq!(retry_backoff(0), std::time::Duration::from_secs(4));
        assert_eq!(retry_backoff(1), std::time::Duration::from_secs(8));
        assert_eq!(retry_backoff(2), std::time::Duration::from_secs(16));
        assert_eq!(retry_backoff(3), std::time::Duration::from_secs(30));
        assert_eq!(retry_backoff(7), std::time::Duration::from_secs(30));
    }
}

/// Normalized pointer position inside a page rect, top-left origin 0..1.
fn norm_page_pt(p: Pos2, page_rect: Rect) -> [f32; 2] {
    [
        ((p.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0),
        ((p.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0),
    ]
}

/// Which text lines a selection rectangle touches (normalized space: the
/// boxes merely overlap the rect, in any direction).
fn drag_lines(lines: &[crate::pdf::TextLine], rect: [f32; 4]) -> Vec<[f32; 4]> {
    lines
        .iter()
        .filter(|l| {
            let q = l.quad;
            q[2] >= rect[0] && q[0] <= rect[2] && q[3] >= rect[1] && q[1] <= rect[3]
        })
        .map(|l| l.quad)
        .collect()
}

/// The selection's per-line mapping patches: each touched line's quad
/// clipped to the sweep box, so the worker's boundary probes hit exactly
/// the characters the sweep crosses.
fn selection_patches(lines: &[crate::pdf::TextLine], rect: [f32; 4]) -> Vec<[f32; 4]> {
    drag_lines(lines, rect)
        .iter()
        .map(|q| {
            [
                q[0].max(rect[0]),
                q[1].max(rect[1]),
                q[2].min(rect[2]),
                q[3].min(rect[3]),
            ]
        })
        .collect()
}

/// The mark beneath a text-anchored note (or a live selection): a soft
/// wash over the words and a chalk line under each line's edge. `armed`
/// (a finished selection waiting for its note) reads a touch stronger.
fn paint_text_mark(painter: &egui::Painter, page_rect: Rect, lines: &[[f32; 4]], armed: bool) {
    let wash = if armed {
        Color32::from_rgba_unmultiplied(255, 214, 165, 95)
    } else {
        Color32::from_rgba_unmultiplied(150, 185, 215, 60)
    };
    let chalk = Color32::from_white_alpha(if armed { 220 } else { 170 });
    for l in lines {
        let r = Rect::from_min_max(
            pos2(
                page_rect.min.x + l[0] * page_rect.width(),
                page_rect.min.y + l[1] * page_rect.height(),
            ),
            pos2(
                page_rect.min.x + l[2] * page_rect.width(),
                page_rect.min.y + l[3] * page_rect.height(),
            ),
        );
        painter.rect_filled(r, CornerRadius::same(2), wash);
        painter.line_segment(
            [pos2(r.left() + 1.0, r.bottom() - 1.5), pos2(r.right() - 1.0, r.bottom() - 1.5)],
            Stroke::new(1.6, chalk),
        );
    }
}

// ==================================================================
// Selection handles: two droplets at a mapped passage's ends, gripped
// the way phones grip words — the front pulls the first character, the
// back pulls the last, and neither may pass its twin.
// ==================================================================

/// Handle geometry, screen pixels.
mod handles {
    /// tip to bulb center — the droplet floats above the words it points at
    pub const DROP: f32 = 16.0;
    /// bulb radius at rest
    pub const RADIUS: f32 = 5.5;
    /// bulb radius hovered or mid-drag
    pub const RADIUS_UP: f32 = 7.0;
    /// generous grab distance around tip or bulb
    pub const GRAB: f32 = 18.0;
}

/// Which drag a grabbed droplet begins: the standing selection's ends, or
/// a stored text note's stored span (adjusted in place on commit).
#[derive(Clone)]
enum Grab {
    Create,
    Note { id: String, orig: crate::model::TextSpan },
}

/// One selection-handle drag. Creation pulls the fresh selection before
/// its note is born; a note pull keeps a preview — the store is touched
/// only when the handle drops, and Esc reverts by dropping the preview.
enum SpanDrag {
    Create {
        page: u32,
        front: bool,
        pointer: [f32; 2],
        sent: [f32; 2],
    },
    Note {
        id: String,
        page: u32,
        orig: crate::model::TextSpan,
        preview: crate::model::TextSpan,
        front: bool,
        pointer: [f32; 2],
        sent: [f32; 2],
    },
}

impl SpanDrag {
    fn page(&self) -> u32 {
        match self {
            SpanDrag::Create { page, .. } | SpanDrag::Note { page, .. } => *page,
        }
    }
    fn sent(&self) -> [f32; 2] {
        match self {
            SpanDrag::Create { sent, .. } | SpanDrag::Note { sent, .. } => *sent,
        }
    }
    fn set_sent(&mut self, p: [f32; 2]) {
        match self {
            SpanDrag::Create { sent, .. } | SpanDrag::Note { sent, .. } => *sent = p,
        }
    }
    fn set_pointer(&mut self, p: [f32; 2]) {
        match self {
            SpanDrag::Create { pointer, .. } | SpanDrag::Note { pointer, .. } => *pointer = p,
        }
    }
}

/// What the desk shows for the handles, on one page, this frame.
struct Reveal {
    /// the span whose line rects the stationary droplets ride: the mapped
    /// selection while it waits for its note; a stored note's span (or
    /// its mid-drag preview) while the pointer visits it
    display: crate::model::TextSpan,
    /// the grab a droplet under the pointer would begin, and which end
    grab: Option<(Grab, bool)>, // bool: true = the front (first character)
    /// the drag in progress on this page: (the pulled end, pointer pos)
    dragging: Option<(bool, [f32; 2])>,
    /// a stored note's words painting their mark while visited — post-its
    /// born from words and link notes keep their passage quiet until
    /// then; marginalia's chalk is always up and paints itself
    note_mark: bool,
}

/// Screen-space tip of each droplet: the passage's first line's left end
/// and last line's right end (the bottom corners of the line quads, in
/// reading order).
fn droplet_tips(lines: &[[f32; 4]], page_rect: Rect) -> Option<(Pos2, Pos2)> {
    let first = lines.first()?;
    let last = lines.last()?;
    let sx = |v: f32| page_rect.min.x + v * page_rect.width();
    let sy = |v: f32| page_rect.min.y + v * page_rect.height();
    Some((pos2(sx(first[0]), sy(first[3])), pos2(sx(last[2]), sy(last[3]))))
}

/// A droplet's bulb center: it floats above the tip it points at.
fn droplet_body(tip: Pos2) -> Pos2 {
    tip - vec2(0.0, handles::DROP)
}

/// Does the pointer ride one of the droplets over `lines`? true = front.
fn droplet_grab_from(lines: &[[f32; 4]], page_rect: Rect, p: [f32; 2]) -> Option<bool> {
    let pointer = pos2(
        page_rect.min.x + p[0] * page_rect.width(),
        page_rect.min.y + p[1] * page_rect.height(),
    );
    let (ft, bt) = droplet_tips(lines, page_rect)?;
    let rides = |tip: Pos2| pointer.distance(tip) < handles::GRAB || pointer.distance(droplet_body(tip)) < handles::GRAB;
    if rides(ft) {
        Some(true)
    } else if rides(bt) {
        Some(false)
    } else {
        None
    }
}

/// The droplet's outline in screen space: tip first and last, the two
/// tangent touch points, then the sampled far-side arc between them.
fn droplet_outline(tip: Pos2, r: f32) -> Vec<Pos2> {
    let c = droplet_body(tip);
    let d = (tip.y - c.y).max(r);
    // where the tangent lines from the tip graze the bulb: the touch point
    // sits where tip→touch ⊥ touch→center
    let k = (r / d).clamp(0.0, 1.0);
    let spread = (1.0 - k * k).sqrt();
    let drop = r * k;
    let lt = pos2(c.x - r * spread, c.y + drop);
    let rt = pos2(c.x + r * spread, c.y + drop);
    // the far-side arc between the two touches, through the bulb's top
    let a0 = (lt.y - c.y).atan2(lt.x - c.x);
    let a1 = (rt.y - c.y).atan2(rt.x - c.x);
    let sweep = (a1 - a0).rem_euclid(std::f32::consts::TAU);
    let mut pts: Vec<Pos2> = vec![tip];
    for i in 0..=24 {
        let ang = a0 + sweep * (i as f32 / 24.0);
        pts.push(pos2(c.x + r * ang.cos(), c.y + r * ang.sin()));
    }
    pts.push(tip);
    pts
}
/// One droplet: a red pin pointing down at an end of the passage, round bulb
/// floating above. The sides are the two true tangent lines from the tip to
/// the bulb — touch, not overshoot — and the outline closes around the
/// bulb's far side: the classic map pin.
fn paint_droplet(painter: &egui::Painter, tip: Pos2, r: f32) {
    painter.add(egui::Shape::Path(egui::epaint::PathShape {
        points: droplet_outline(tip, r),
        closed: true,
        fill: crate::theme::PIN_RED.into(),
        stroke: egui::Stroke::new(1.0, Color32::from_rgb(140, 40, 40)).into(),
    }));
}

/// The handles over a page: a visited note's words under their wash, two
/// droplets on the passage's ends — the dragged one riding the pointer,
/// both a touch larger while gripped.
fn paint_reveal(ui: &Ui, page_rect: Rect, rv: &Reveal) {
    if rv.note_mark {
        paint_text_mark(ui.painter(), page_rect, &rv.display.lines, true);
    }
    let Some((mut ft, mut bt)) = droplet_tips(&rv.display.lines, page_rect) else { return };
    let to_screen = |p: [f32; 2]| {
        pos2(
            page_rect.min.x + p[0] * page_rect.width(),
            page_rect.min.y + p[1] * page_rect.height(),
        )
    };
    match rv.dragging {
        Some((true, p)) => ft = to_screen(p),
        Some((false, p)) => bt = to_screen(p),
        None => {}
    }
    let rf = if rv.dragging.map(|(f, _)| f).unwrap_or(false)
        || rv.grab.as_ref().map(|(_, f)| *f).unwrap_or(false)
    {
        handles::RADIUS_UP
    } else {
        handles::RADIUS
    };
    let rb = if rv.dragging.map(|(f, _)| !f).unwrap_or(false)
        || rv.grab.as_ref().map(|(_, f)| !*f).unwrap_or(false)
    {
        handles::RADIUS_UP
    } else {
        handles::RADIUS
    };
    paint_droplet(ui.painter(), ft, rf);
    paint_droplet(ui.painter(), bt, rb);
}

/// A ring that fills clockwise from 12 o'clock up to `frac` — the loading
/// cue on a cold page. A faint full ring beneath; egui has no arc
/// primitive, so both rings are dense sampled points, as the spinner does.
fn paint_fill_ring(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    frac: f32,
    bg: Color32,
    fg: Color32,
) {
    let ring = |span: f32, steps: usize, color: Color32, width: f32| {
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = i as f32 / steps as f32 * span * std::f32::consts::TAU;
                // start at 12 o'clock, sweep clockwise
                center + radius * vec2(a.sin(), -a.cos())
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(width, color)));
    };
    ring(1.0, 32, bg, 1.5);
    if frac > 0.0 {
        let steps = ((frac * 32.0).ceil() as usize).max(2);
        ring(frac, steps, fg, 2.5);
    }
}

/// One page's first-planted tab wins the pennant color (tabs arrive in
/// planting order; the stored x is only a record of where its station was).
fn ruler_flag_pages(flags: &[Flag]) -> Vec<(u32, [u8; 3])> {
    let mut best: std::collections::BTreeMap<u32, [u8; 3]> = Default::default();
    for f in flags {
        best.entry(f.page).or_insert(crate::model::flag_rgb(&f.color));
    }
    best.into_iter().collect()
}

/// Just the tab's tip: shadow + colored tongue above an edge at `pivot`
/// (the point ON the edge). Bodies and the skyline share it — the sky is
/// a tab without its paper, nothing more. `lifted` grows the shadow.
fn paint_tab_tip(ui: &Ui, rgb: [u8; 3], pivot: Pos2, cw: f32, tip: f32, tilt: f32, lifted: bool) {
    let painter = ui.painter();
    let r = Rot2::from_angle(tilt);
    let pt = |v: Vec2| pivot + r * v;
    let tip_c = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    let (sx, sy, sa) = if lifted { (4.0, 6.5, 120u8) } else { (2.2, 3.2, 70u8) };
    // shadow = the rotated tongue itself, offset screen-down: it falls
    // with the tab in any orientation (hanging on the page or lying flat
    // in the strip) instead of staying in the page frame
    let shadow: Vec<Pos2> = [
        vec2(-cw * 0.5, -tip),
        vec2(cw * 0.5, -tip),
        vec2(cw * 0.5, 0.0),
        vec2(-cw * 0.5, 0.0),
    ]
    .iter()
    .map(|v| pt(*v) + vec2(sx, sy))
    .collect();
    painter.add(Shape::convex_polygon(
        shadow,
        Color32::from_black_alpha(sa),
        Stroke::NONE,
    ));
    let tip_pts = vec![
        pt(vec2(-cw * 0.5, -tip)),
        pt(vec2(cw * 0.5, -tip)),
        pt(vec2(cw * 0.5, 0.0)),
        pt(vec2(-cw * 0.5, 0.0)),
    ];
    painter.add(Shape::convex_polygon(tip_pts, tip_c, Stroke::NONE));
}

/// Paint one tab at `pivot` (the point ON the page's top edge under the
/// tab's centre). `tilt` carries the per-tab wobble — or the whole
/// quarter-turn when the tab lies down in the sidebar. `label_angle` is
/// the ink's own rotation: vertical (spine-reading) on the page, upright
/// (left-to-right) in the strip. `lifted` = being carried: straight,
/// fatter shadow.
fn paint_tab(
    ui: &Ui,
    flag: &Flag,
    pivot: Pos2,
    cw: f32,
    body: f32,
    tip: f32,
    tilt: f32,
    lifted: bool,
    hide_label: bool,
    label_angle: f32,
) {
    let painter = ui.painter();
    let r = Rot2::from_angle(tilt);
    let pt = |v: Vec2| pivot + r * v;
    let rgb = crate::model::flag_rgb(&flag.color);
    paint_tab_tip(ui, rgb, pivot, cw, tip, tilt, lifted);

    let frost = if lifted {
        Color32::from_rgba_unmultiplied(249, 249, 246, 230)
    } else {
        Color32::from_rgba_unmultiplied(247, 247, 244, 205)
    };
    let frost_line = Color32::from_rgba_unmultiplied(126, 128, 133, 130);

    // the frosted body pressed on the page — milky, page text ghosts through
    let body_pts = vec![
        pt(vec2(-cw * 0.5, 0.0)),
        pt(vec2(cw * 0.5, 0.0)),
        pt(vec2(cw * 0.5, body)),
        pt(vec2(-cw * 0.5, body)),
    ];
    painter.add(Shape::convex_polygon(
        body_pts,
        frost,
        Stroke::new(1.0, frost_line),
    ));

    // the crease: fold shadow just inside the page edge
    painter.line_segment(
        [pt(vec2(-cw * 0.5, 0.8)), pt(vec2(cw * 0.5, 0.8))],
        Stroke::new(1.4, Color32::from_black_alpha(34)),
    );

    // the label runs along the tab, reading bottom-to-top like a spine,
    // in the same handwritten pen as every note
    if !flag.label.trim().is_empty() && !hide_label {
        paint_text_rotated(
            ui,
            pt(vec2(0.0, body * 0.5)),
            label_angle,
            flag.label.trim(),
            FontId::new(
                (body * 0.16).clamp(8.5, 13.0),
                egui::FontFamily::Name(crate::theme::NOTE_FONT_FAMILY.into()),
            ),
            body - 10.0,
            Color32::from_rgb(64, 66, 72),
        );
    }
}

/// Rotated single-line text: lay out upright, then rotate the galley
/// around the position so its centre lands on `center`.
fn paint_text_rotated(
    ui: &Ui,
    center: Pos2,
    angle: f32,
    text: &str,
    font: FontId,
    max_len: f32,
    color: Color32,
) {
    let id_for = |s: f32| FontId::new(s, font.family.clone());
    let mut size = font.size;
    let mut galley = ui.painter().layout_no_wrap(text.to_owned(), id_for(size), color);
    let mut sz = galley.size();
    if sz.x > max_len && sz.x > 0.0 {
        size = (size * max_len / sz.x).max(6.0);
        galley = ui.painter().layout_no_wrap(text.to_owned(), id_for(size), color);
        sz = galley.size();
    }
    let half = Rot2::from_angle(angle) * vec2(sz.x * 0.5, sz.y * 0.5);
    let mut ts = TextShape::new(center - half, galley, color);
    ts.angle = angle;
    ui.painter().add(ts);
}

#[cfg(test)]
mod stack_tests {
    use super::*;

    /// Oversized cards (wider/taller than the page) must not panic the
    /// clamps — regression for the launch crash (f32 clamp min > max).
    #[test]
    fn stack_along_tolerates_oversized_cards() {
        for frac in [1.16_f32, 1.55, 2.0, 3.0] {
            let mut s = Vec::new();
            let x = stack_along_v(0.5, &mut s, frac);
            assert!(x.is_finite());
            let mut s = Vec::new();
            let y = stack_along_h(0.5, &mut s, frac);
            assert!(y.is_finite());
            let _ = (x, y);
        }
        // stacked neighbors with oversized cards too — one stack per axis,
        // mirroring how compute_auto_hangs keeps separate top/bottom and
        // left/right stacks
        let mut sv = Vec::new();
        let mut sh = Vec::new();
        for _ in 0..40 {
            let _ = stack_along_v(0.9, &mut sv, 2.5);
            let _ = stack_along_h(0.1, &mut sh, 2.5);
        }
        assert_eq!(sv.len(), 40);
        assert_eq!(sh.len(), 40);
    }
}

fn tinted(c: [u8; 3], factor: f32) -> Color32 {
    Color32::from_rgb(
        ((c[0] as f32 * factor).min(255.0)) as u8,
        ((c[1] as f32 * factor).min(255.0)) as u8,
        ((c[2] as f32 * factor).min(255.0)) as u8,
    )
}

/// Paper silhouette: the card's four corners, tilted and jittered per seed.
fn paper_corners(card: Rect, seed: u64, scale: f32) -> [Pos2; 4] {
    let c = card.center();
    let theta = (hash01(seed) - 0.5) * 0.0803; // ±2.3° tilt
    let base = [
        card.left_top(),
        card.right_top(),
        card.right_bottom(),
        card.left_bottom(),
    ];
    let mut out = [pos2(0.0, 0.0); 4];
    for (i, b) in base.iter().enumerate() {
        let v = *b - c;
        // per-corner orthogonality slop, capped at ±1°
        let eps = (hash01(seed + (i as u64 + 7) * 977) - 0.5) * 0.0349;
        let a = theta + eps;
        let (sn, cs) = (a.sin(), a.cos());
        out[i] = pos2(c.x + (v.x * cs - v.y * sn) * scale, c.y + (v.x * sn + v.y * cs) * scale);
    }
    out
}

/// Paint one analog post-it: layered shadow, grain mesh with edge shading,
/// and a dog-ear curl on a seeded corner.
/// Four corners of `rect` rotated by `theta` around its center — the
/// laid-paper tilt, uniform and optionally scaled (no per-corner slop; the
/// hand-laid feel lives in the seeded angle itself).
fn tilt_corners(rect: Rect, theta: f32, scale: f32) -> [Pos2; 4] {
    let c = rect.center();
    let (sn, cs) = theta.sin_cos();
    let mut out = [pos2(0.0, 0.0); 4];
    for (i, b) in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ]
    .iter()
    .enumerate()
    {
        let v = *b - c;
        out[i] = pos2(
            c.x + (v.x * cs - v.y * sn) * scale,
            c.y + (v.x * sn + v.y * cs) * scale,
        );
    }
    out
}

/// One page laid on the desk: soft shadow sprite, the rendered page
/// (or its quiet placeholder) tilted by `theta`, and a slim charcoal
/// caption strip bearing `label`. Returns the photo's tilted corners.
fn paint_page_photo(
    painter: &egui::Painter,
    // shadow: on the desk only; None keeps the photo flat (it already
    // sits on a mat, and a large sprite would swallow the caption zone)
    shadow: Option<&egui::TextureHandle>,
    tex: Option<&egui::TextureHandle>,
    photo: Rect,
    theta: f32,
    lifted: bool,
    label: &str,
    label_ink: Color32,
    strip_h: f32,
) -> [Pos2; 4] {
    let l = if lifted { 1.0 } else { 0.0 };
    let corners = tilt_corners(photo, theta, 1.0 + 0.045 * l);

    // one soft gaussian sprite under an inflated unrotated quad — on the
    // desk. On a mat (None) the photo stays flat: a large sprite drawn
    // over the mat's caption zone swallows the caption ink whole.
    if let Some(shadow) = shadow {
        let off = vec2(2.0 + 3.0 * l, 3.5 + 5.0 * l);
        let q = photo.expand2(vec2(22.0 + 9.0 * l, 22.0 + 9.0 * l));
        let mut sm = egui::Mesh::default();
        sm.texture_id = shadow.id();
        let vc = Color32::from_black_alpha(if lifted { 255 } else { 220 });
        for (pos, uv) in [
            (q.left_top(), pos2(0.0, 0.0)),
            (q.right_top(), pos2(1.0, 0.0)),
            (q.right_bottom(), pos2(1.0, 1.0)),
            (q.left_bottom(), pos2(0.0, 1.0)),
        ] {
            sm.vertices.push(egui::epaint::Vertex {
                pos: pos + off,
                color: vc,
                uv,
            });
        }
        sm.indices.extend([0u32, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(sm));
    }

    // the photo itself (uv 0..1 over the tilted quad), or the placeholder
    let mut m = egui::Mesh::default();
    if let Some(tex) = tex {
        m.texture_id = tex.id();
        m.indices.extend([0u32, 1, 2, 0, 2, 3]);
        for (p, uv) in corners
            .into_iter()
            .zip([
                pos2(0.0, 0.0),
                pos2(1.0, 0.0),
                pos2(1.0, 1.0),
                pos2(0.0, 1.0),
            ])
        {
            m.vertices.push(egui::epaint::Vertex {
                pos: p,
                color: Color32::WHITE,
                uv,
            });
        }
        painter.add(egui::Shape::mesh(m));
    } else {
        painter.add(egui::Shape::Path(egui::epaint::PathShape {
            points: corners.to_vec(),
            closed: true,
            fill: Color32::from_rgb(208, 202, 190),
            stroke: egui::Stroke::new(1.0, Color32::from_black_alpha(55)).into(),
        }));
    }

    // if a strip is wanted, it rides under the photo — the photo above it
    // stays the page, whole, at its own aspect
    if strip_h > 0.0 && !label.is_empty() {
        let strip = Rect::from_min_max(
            pos2(photo.left(), photo.bottom() + 1.0),
            pos2(photo.right(), photo.bottom() + 1.0 + strip_h),
        );
        let sc = tilt_corners(strip, theta, 1.0 + 0.045 * l);
        painter.add(egui::epaint::Shape::Path(egui::epaint::PathShape {
            points: sc.to_vec(),
            closed: true,
            fill: Color32::from_rgba_premultiplied(40, 38, 36, 214),
            stroke: egui::Stroke::NONE.into(),
        }));
        // the label rides the strip's center, upright — a 2° skew would
        // cost far more legibility than it buys charm
        painter.text(
            strip.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.5),
            label_ink,
        );
    }
    corners
}

fn paint_paper(
    painter: &egui::Painter,
    card: Rect,
    seed: u64,
    fill: [u8; 3],
    grain: &egui::TextureHandle,
    shadow: &egui::TextureHandle,
    lifted: bool,
) {
    let scale = if lifted { 1.04 } else { 1.0 };
    let corners = paper_corners(card, seed, scale);

    // blurred shadow: ONE soft gaussian sprite under an inflated quad
    let l = if lifted { 1.0 } else { 0.0 };
    let off = vec2(2.0 + 3.0 * l, 3.5 + 5.0 * l);
    let inflate = 22.0 + 9.0 * l;
    let q = card.expand2(vec2(inflate, inflate));
    let mut sm = egui::Mesh::default();
    sm.texture_id = shadow.id();
    let vc = Color32::from_black_alpha(if lifted { 255 } else { 225 });
    for (pos, uv) in [
        (q.left_top(), pos2(0.0, 0.0)),
        (q.right_top(), pos2(1.0, 0.0)),
        (q.right_bottom(), pos2(1.0, 1.0)),
        (q.left_bottom(), pos2(0.0, 1.0)),
    ] {
        sm.vertices.push(egui::epaint::Vertex {
            pos: pos + off,
            color: vc,
            uv,
        });
    }
    sm.indices.extend([0u32, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(sm));

    // the card: opaque grain tile × per-corner shading (fake gradient)
    let ns = 46.0;
    let uvs = [
        pos2(0.0, 0.0),
        pos2(card.width() / ns, 0.0),
        pos2(card.width() / ns, card.height() / ns),
        pos2(0.0, card.height() / ns),
    ];
    let shade = [1.045, 1.01, 0.94, 0.98];
    let mut mesh = egui::Mesh::default();
    mesh.texture_id = grain.id();
    for (i, pt) in corners.iter().enumerate() {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *pt,
            color: tinted(fill, shade[i]),
            uv: uvs[i],
        });
    }
    mesh.indices.extend([0u32, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn editor_should_commit(ui: &Ui, resp: &egui::Response, rect: Rect, fresh: bool) -> bool {
    let escaped = ui.input(|i| i.key_pressed(Key::Escape));
    if escaped {
        return true;
    }
    if resp.lost_focus() {
        return true;
    }
    let (released, pos) = ui.input(|i| (i.pointer.primary_released(), i.pointer.latest_pos()));
    // the pass that opens an editor is the pass of the very click that
    // opened it (a born-from-words note is created by one toolbar click);
    // during the grace that release is creation, not "clicked away"
    if fresh {
        return false;
    }
    released && matches!(pos, Some(p) if !rect.expand(12.0).contains(p))
}

pub fn note_color_ui(name: &str) -> Color32 {
    let [r, g, b] = note_color_parts(name);
    Color32::from_rgb(r, g, b)
}

#[allow(dead_code)] // returns with the card-colors pass
pub fn border_color_ui(name: &str) -> Color32 {
    let [r, g, b] = darker_parts(note_color_parts(name), 0.72);
    Color32::from_rgb(r, g, b)
}

fn card_focus(ann: &Annotation, page_rect: Rect) -> Pos2 {
    // (pin x, pin y, or the margin edge for marginalia)
    let (fx, fy) = match ann.anchor {
        Anchor::PostIt { x, y, .. } => (Some(x), Some(y)),
        Anchor::TextPin { ref span, .. } => {
            let [px, py] = span.pin();
            (Some(px), Some(py))
        }
        Anchor::Margin { y } => {
            (None, Some(y))
        }
        Anchor::TextMargin { ref span } => (None, Some(span.margin_y())),
        Anchor::ExtPostIt { x, y, .. } => (Some(x), Some(y)),
        Anchor::ExtTextPin { ref span, .. } => {
            let [px, py] = span.pin();
            (Some(px), Some(py))
        }
    };
    match (fx, fy) {
        (Some(x), Some(y)) => pos2(
            page_rect.min.x + x * page_rect.width(),
            page_rect.min.y + y * page_rect.height(),
        ),
        (None, Some(y)) => pos2(
            page_rect.min.x - 2.0,
            page_rect.min.y + y * page_rect.height(),
        ),
        _ => page_rect.min,
    }
}

/// Where a line from `from` to the center of `rect` first touches `rect`
/// (the thread should end on the card's border, not inside it).
fn edge_point_toward(rect: Rect, from: Pos2) -> Pos2 {
    if rect.contains(from) {
        return from;
    }
    let center = rect.center();
    let seg = center - from;
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..14 {
        let mid = (lo + hi) * 0.5;
        let q = from + seg * mid;
        if rect.contains(q) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    from + seg * hi
}

#[cfg(test)]
mod ruler_marks_tests {
    use super::*;

    fn ann(page: u32, margin: bool) -> Annotation {
        Annotation {
            id: uuid::Uuid::new_v4().to_string(),
            page,
            anchor: if margin {
                Anchor::Margin { y: 0.5 }
            } else {
                Anchor::PostIt { x: 0.5, y: 0.5, card: None, card_s: None, size: None }
            },
            body: String::new(),
            color: "yellow".into(),
            created_at: 0,
            updated_at: 0,
        }
    }

    /// The ruler shows one dot per page, not per note — a page with three
    /// post-its and a marginalium contributes exactly one red and one blue.
    /// Link notes are a third class and never borrow the others' colors.
    #[test]
    fn ruler_marks_dedupe_by_page_and_kind() {
        let anns = vec![ann(6, false), ann(6, false), ann(6, true), ann(7, true)];
        let (reds, blues, steels) = ruler_page_marks(&anns);
        assert_eq!(reds, vec![6]);
        assert_eq!(blues, vec![6, 7]);
        assert!(steels.is_empty(), "no link notes in this fixture");
        let (reds, blues, steels) = ruler_page_marks(&[]);
        assert!(
            reds.is_empty() && blues.is_empty() && steels.is_empty(),
            "empty book, empty ruler"
        );
    }

    #[test]
    fn ext_notes_are_their_own_ruler_class() {
        let mut anns = vec![ann(3, false)];
        anns[0].anchor = Anchor::ExtPostIt {
            target: LinkTarget::Page { book: "fp-x".into(), page: 2 },
            x: 0.5,
            y: 0.5,
            card: None,
            card_s: None,
            size: None,
        };
        let (reds, blues, steels) = ruler_page_marks(&anns);
        assert!(reds.is_empty() && blues.is_empty());
        assert_eq!(steels, vec![3], "a link note marks its page in steel");
    }
}

#[cfg(test)]
mod margin_solve_tests {
    use super::*;

    fn run(cols: &[MarginCol]) -> Vec<(String, f32, f32)> {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(900.0, 700.0)));
        let mut out = Vec::new();
        let mut full = ctx.run_ui(raw, |ui| {
            out = solve_margin_boxes(ui, 700.0, cols.to_vec());
        });
        full.textures_delta.clear(); // test pass: no renderer consumes fonts
        out
    }

    fn col(id: &str, dot_y: f32, body: &str, natural_w: f32, max_w: f32) -> MarginCol {
        MarginCol {
            id: id.into(),
            dot_y,
            body: body.into(),
            natural_w,
            max_w,
        }
    }

    fn find(out: &[(String, f32, f32)], id: &str) -> (f32, f32) {
        let (_, t, w) = out.iter().find(|(i, _, _)| i == id).unwrap();
        (*t, *w)
    }

    #[test]
    fn a_crowded_marginalia_widens_into_its_gap() {
        // ~44 chars: two rows at the natural 238px wrap, one row when wide
        let body = "alpha beta gamma delta epsilon zeta eta theta";
        let out = run(&vec![
            col("a", 100.0, &body, 238.0, 460.0),
            col("b", 140.0, "single", 238.0, 460.0),
        ]);
        let (ta, wa) = find(&out, "a");
        let (tb, _) = find(&out, "b");
        assert!(wa > 238.0, "clashing box widens (got {}px)", wa);
        assert_eq!(ta, 100.0, "top stays pinned at the dot");
        assert_eq!(tb, 140.0, "the pin sits at its dot, unmoved");
    }

    #[test]
    fn single_line_pins_refuse_and_the_movable_note_defers_past_them() {
        // long body: many rows even at the widened width cap, so remedy
        // one is exhausted and the note must give way to the pin
        let body = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi "
            .repeat(2);
        let out = run(&vec![
            col("a", 0.0, &body, 90.0, 120.0),
            col("b", 40.0, "hi", 238.0, 460.0),
        ]);
        let (ta, _) = find(&out, "a");
        let (tb, _) = find(&out, "b");
        assert_eq!(tb, 40.0, "the pin refuses to move");
        assert!(
            ta >= 40.0 + 42.0 + 4.0,
            "the movable note defers below the pin, clear of it (got {})",
            ta
        );
    }

    #[test]
    fn uncrowded_columns_keep_original_widths() {
        let out = run(&vec![
            col("a", 0.0, "hello world", 238.0, 460.0),
            col("b", 300.0, "another note", 238.0, 460.0),
        ]);
        let (ta, wa) = find(&out, "a");
        let (tb, wb) = find(&out, "b");
        assert_eq!(wa, 238.0, "no pressure, no widening");
        assert_eq!(wb, 238.0);
        assert_eq!(ta, 0.0);
        assert_eq!(tb, 300.0);
    }
}

#[cfg(test)]
mod flag_tests {
    use super::*;

    #[test]
    fn render_requests_dedupe() {
        // a fresh wish queues as-is; a duplicate never downgrades; an
        // upgrade grows the wish in place; the list stays page-unique
        let mut q = Vec::new();
        merge_wish(&mut q, 5, 520);
        merge_wish(&mut q, 5, 2000);
        merge_wish(&mut q, 7, 520);
        assert_eq!(q, vec![(5, 2000), (7, 520)]);
        merge_wish(&mut q, 5, 520); // downgrade refused
        merge_wish(&mut q, 7, 2000);
        assert_eq!(q, vec![(5, 2000), (7, 2000)]);
        merge_wish(&mut q, 9, 520);
        assert_eq!(q.len(), 3);
    }

    #[test]
    fn stations_are_addresses_with_end_nudges_and_right_hugging_siblings() {
        let (cw, w) = (16.0, 800.0);
        // mid-book: the exact percentage, no band, no fudge
        let mid = flag_station_x(21, 41, w, cw, 0);
        assert!((mid - 0.5).abs() < 1e-6);
        // the ends nudge inward by just over half a tab width, nothing more
        let pad = (cw * 0.5 + 1.0) / w;
        assert!((flag_station_x(1, 41, w, cw, 0) - pad).abs() < 1e-6);
        assert!((flag_station_x(41, 41, w, cw, 0) - (1.0 - pad)).abs() < 1e-6);
        // a sibling hugs right with a tiny gap; it stays near the address
        let sib = flag_station_x(21, 41, w, cw, 1);
        let step = (cw + 3.0) / w;
        assert!(((sib - mid) - step).abs() < 1e-6);
        assert!(sib - mid < 0.06, "the sibling gap is tiny");
        // a single-page book centers its lone sheet
        assert!((flag_station_x(1, 1, w, cw, 0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn pennants_dedupe_per_page_and_take_the_first_tab_color() {
        let f = |page: u32, x: f32, color: &str| Flag {
            id: format!("{page}-{x}-{color}"),
            page,
            x,
            color: color.to_owned(),
            label: String::new(),
            created_at: 0,
            updated_at: 0,
        };
        let flags = vec![
            f(7, 0.5, "red"), // first planted on p.7 → red wins
            f(7, 0.2, "green"),
            f(7, 0.8, "blue"),
            f(3, 0.6, "yellow"),
        ];
        let out = ruler_flag_pages(&flags);
        assert_eq!(out.len(), 2, "one pennant per page: {out:?}");
        assert_eq!(out[0], (3, [242, 200, 56]));
        assert_eq!(out[1], (7, [232, 74, 74]));
    }
}

#[cfg(test)]
mod text_selection_tests {
    use super::*;
    use crate::pdf::TextLine;

    fn line(quad: [f32; 4]) -> TextLine {
        TextLine {
            quad,
            start: 0,
            end: 1,
        }
    }

    #[test]
    fn a_drag_picks_the_lines_it_touches_in_reading_order() {
        let lines = vec![
            line([0.10, 0.10, 0.90, 0.14]),
            line([0.10, 0.20, 0.90, 0.24]),
            line([0.10, 0.30, 0.90, 0.34]),
        ];
        // a sweep across line two only
        let got = drag_lines(&lines, [0.2, 0.18, 0.8, 0.26]);
        assert_eq!(got, vec![[0.10, 0.20, 0.90, 0.24]]);
        // grazes one and three (thin rect misses the middle)
        let got = drag_lines(&lines, [0.0, 0.10, 1.0, 0.14]);
        assert_eq!(got, vec![[0.10, 0.10, 0.90, 0.14]]);
        // empty paper picks nothing
        assert!(drag_lines(&lines, [0.0, 0.95, 1.0, 0.99]).is_empty());
    }
}

#[cfg(test)]
mod selection_handle_tests {
    use super::*;

    const PR: Rect = Rect::from_min_max(pos2(50.0, 50.0), pos2(650.0, 850.0));
    use crate::store::with_store;

    fn span(lines: Vec<[f32; 4]>) -> crate::model::TextSpan {
        crate::model::TextSpan {
            start: 10,
            end: 40,
            lines,
            quote: "some words".into(),
        }
    }

    fn two_lines() -> Vec<[f32; 4]> {
        vec![[0.20, 0.10, 0.80, 0.20], [0.15, 0.30, 0.85, 0.40]]
    }

    fn page_pt(p: [f32; 2]) -> Pos2 {
        pos2(
            PR.min.x + p[0] * PR.width(),
            PR.min.y + p[1] * PR.height(),
        )
    }

    #[test]
    fn droplets_park_at_the_passage_ends() {
        let (ft, bt) = droplet_tips(&two_lines(), PR).unwrap();
        // the front droplet hugs the FIRST line's bottom-left, the back
        // droplet the LAST line's bottom-right
        assert!((ft.x - page_pt([0.20, 0.20]).x).abs() < 1e-4);
        assert!((ft.y - page_pt([0.0, 0.20]).y).abs() < 1e-4);
        assert!((bt.x - page_pt([0.85, 0.0]).x).abs() < 1e-4);
        assert!((bt.y - page_pt([0.0, 0.40]).y).abs() < 1e-4);
        assert!(droplet_tips(&[], PR).is_none(), "an empty span shows nothing");
    }

    #[test]
    fn the_pointer_grabs_the_droplet_it_rides() {
        let lines = two_lines();
        // front tip: bottom-left of line one
        let ft = [0.20, 0.20];
        // back body: floating above the LAST line's bottom-right
        let bt_body = [0.85, 0.40 - handles::DROP / PR.height()];
        // near the front droplet (tip and bulb both grab)
        assert_eq!(droplet_grab_from(&lines, PR, [ft[0] + 0.008, ft[1] + 0.004]), Some(true));
        assert_eq!(droplet_grab_from(&lines, PR, bt_body), Some(false));
        // plain words in between are paper, not handles
        assert_eq!(droplet_grab_from(&lines, PR, [0.5, 0.35]), None);
        // and none for a span without lines
        assert_eq!(droplet_grab_from(&[], PR, [0.5, 0.35]), None);
    }

    #[test]
    fn the_droplet_silhouette_is_a_map_pin() {
        // at rest size: tip below, bulb above, sides tangent
        let tip = pos2(300.0, 200.0);
        let pts = droplet_outline(tip, handles::RADIUS);
        // the two side touches graze the bulb: tip→touch ⊥ touch→center
        let c = droplet_body(tip);
        for p in [pts[1], pts[pts.len() - 2]] {
            let dx = (p.x - tip.x) * (p.x - c.x);
            let dy = (p.y - tip.y) * (p.y - c.y);
            assert!(
                (dx + dy).abs() < 1e-3,
                "the side must be tangent at ({}, {}): dot = {}",
                p.x, p.y, dx + dy
            );
        }
        // the arc passes through the bulb's far side: the highest outline
        // point touches the top of the circle, never overshoots it
        let top = pts
            .iter()
            .copied()
            .min_by(|a, b| a.y.partial_cmp(&b.y).unwrap())
            .unwrap();
        assert!((top.y - (c.y - handles::RADIUS)).abs() < 1e-2);
        // and the outline starts and ends at the tip — no stray spikes
        assert_eq!(*pts.first().unwrap(), tip);
        assert_eq!(*pts.last().unwrap(), tip);
        // bigger grabbed bulb: the tangency survives the radius change
        let pts = droplet_outline(tip, handles::RADIUS_UP);
        let c = droplet_body(tip);
        for p in [pts[1], pts[pts.len() - 2]] {
            let dot = (p.x - tip.x) * (p.x - c.x) + (p.y - tip.y) * (p.y - c.y);
            assert!(dot.abs() < 1e-3);
        }
    }

    /// A reader over a real temp-store book, with one text note on page 1.
    fn note_reader() -> (Reader, Annotation) {
        let dir = std::env::temp_dir().join(format!(
            "marg-handles-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::Store::open(&dir.join("test.db")).unwrap(),
        ));
        let id = store
            .lock()
            .unwrap()
            .upsert_book("fp-handles", "/tmp/x.pdf", "T", crate::model::BookFormat::Pdf, 1, 1)
            .unwrap();
        store.lock().unwrap().set_meta("last_folder", "/tmp").unwrap();
        let meta = crate::model::BookMeta {
            id,
            fingerprint: "fp-handles".into(),
            path: "/tmp/x.pdf".into(),
            title: "Handle Book".into(),
            author: None,
            format: crate::model::BookFormat::Pdf,
            page_count: Some(6),
            size_bytes: 0,
            mtime: 0,
            has_thumb: false,
        };
        let ann = Annotation {
            id: uuid::Uuid::new_v4().to_string(),
            page: 2,
            anchor: Anchor::TextPin {
                span: span(two_lines()),
                card: None,
                card_s: None,
                size: None,
            },
            body: String::new(),
            color: "yellow".into(),
            created_at: 0,
            updated_at: 0,
        };
        with_store(&store, |s| s.insert_annotation(id, &ann)).unwrap();
        let reader = Reader::open(store, meta);
        (reader, ann)
    }

    fn mapped(lines: Vec<[f32; 4]>, start: u32, end: u32, quote: &str) -> MappedSpan {
        MappedSpan {
            start,
            end,
            lines,
            quote: quote.into(),
        }
    }

    #[test]
    fn creation_offer_prefers_the_standing_selection() {
        let (mut r, _ann) = note_reader();
        assert!(r.handle_reveal(1, &[], PR, Some(pos2(300.0, 400.0)), true).is_none());
        // standing selection on page 1: its ends are always offered, even
        // with the pointer parked nowhere near them
        r.selection = Some((1, [0.1, 0.1, 0.6, 0.13]));
        r.mapped = Some((1, mapped(two_lines(), 10, 40, "some words")));
        let rv = r
            .handle_reveal(1, &[], PR, Some(pos2(300.0, 400.0)), true)
            .expect("a standing selection always offers its ends");
        assert!(rv.grab.is_none() && rv.dragging.is_none() && !rv.note_mark);
        // hovering the front droplet offers the creation grab
        let rv = r
            .handle_reveal(1, &[], PR, Some(page_pt([0.21, 0.21])), true)
            .unwrap();
        let (grab, front) = rv.grab.expect("the pointer rides the front droplet");
        assert!(matches!(grab, Grab::Create) && front);
        // another visit mode (panning) shows nothing
        assert!(r.handle_reveal(1, &[], PR, Some(page_pt([0.21, 0.21])), false).is_none());
    }

    #[test]
    fn a_stored_note_reveals_its_words_under_the_pointer() {
        let (r, ann) = note_reader();
        let anns = vec![ann.clone()];
        // the pointer on the note's passage (ann lives on page 2)
        let rv = r
            .handle_reveal(2, &anns, PR, Some(page_pt([0.5, 0.25])), true)
            .expect("the pointer rides the note's words");
        assert!(rv.note_mark, "a post-it's stored words show their mark");
        let _ = rv.grab; // parked between the handles: no grab necessarily
        // and its droplets grab: parked on the floating back bulb
        let bt_body = [0.85, 0.40 - handles::DROP / PR.height()];
        let rv = r
            .handle_reveal(2, &anns, PR, Some(page_pt(bt_body)), true)
            .unwrap();
        let (grab, front) = rv.grab.expect("the hanging back bulb of the stored note");
        match grab {
            Grab::Note { id, orig } => {
                assert_eq!(id, ann.id);
                assert_eq!(orig, span(two_lines()));
            }
            _ => panic!("a stored note grab, not a creation grab"),
        }
        assert!(!front);
    }

    #[test]
    fn a_note_drag_previews_then_commits_in_the_store() {
        let (mut r, ann) = note_reader();
        // grab the note's back end
        r.begin_span_drag(
            2,
            Grab::Note { id: ann.id.clone(), orig: span(two_lines()) },
            false,
            Some(pos2(500.0, 655.0)),
            PR,
        );
        let r0 = r.span_req;
        // the answer lands (newest request, drag live): a shorter span
        let answer = mapped(vec![two_lines()[0]], 10, 20, "some");
        r.span_req += 1;
        r.apply_span_answer(2, r.span_req, Some(answer));
        // the preview rides, the store sleeps
        let stored_ann = r.fetch_annotation(&ann.id).unwrap();
        match &stored_ann.anchor {
            Anchor::TextPin { span, .. } => assert_eq!(span.end, 40, "the store still holds the old span"),
            _ => panic!("fixture was a text note"),
        }
        // release commits: the span (and its words) land in SQLite
        let preview = match self_span(&r) {
            Some(s) => s,
            None => panic!("the mid-drag preview vanished"),
        };
        r.commit_note_span(&ann.id, &span(two_lines()), &preview);
        let committed = r.fetch_annotation(&ann.id).unwrap();
        match &committed.anchor {
            Anchor::TextPin { span, .. } => {
                assert_eq!(span.end, 20);
                assert_eq!(span.quote, "some");
                assert_eq!(span.lines.len(), 1);
            }
            _ => panic!("fixture was a text note"),
        }
        assert!(committed.updated_at > 0, "the adjustment bumps the timestamp");
        // and the page of record: re-read from SQLite
        let all = with_store(&r.store, |s| s.annotations_for_book(r.book.id)).unwrap();
        let from_db = all.iter().find(|a| a.id == ann.id).unwrap();
        match &from_db.anchor {
            Anchor::TextPin { span, .. } => assert_eq!(span.end, 20, "the store row moved"),
            _ => panic!("fixture was a text note"),
        }
        // a commit that returns home writes nothing
        let before = r.fetch_annotation(&ann.id).unwrap();
        r.commit_note_span(&ann.id, &span(two_lines()), &span(two_lines()));
        let after = r.fetch_annotation(&ann.id).unwrap();
        assert_eq!(before.updated_at, after.updated_at);
        assert_eq!(r.span_req, r0 + 1, "only one refinement flew in this test");
    }

    fn self_span(r: &Reader) -> Option<crate::model::TextSpan> {
        match &r.span_drag {
            Some(SpanDrag::Note { preview, .. }) => Some(preview.clone()),
            _ => None,
        }
    }

    #[test]
    fn lagging_answers_and_dead_drags_are_refused() {
        let (mut r, _ann) = note_reader();
        r.begin_span_drag(
            1,
            Grab::Create,
            true,
            Some(pos2(120.0, 80.0)),
            PR,
        );
        r.span_req += 1;
        let stale_req = r.span_req - 1;
        // an older request number never re-appears
        r.apply_span_answer(1, stale_req, Some(mapped(two_lines(), 0, 5, "old")));
        assert!(r.mapped.is_none(), "a lagging answer is refused");
        // the newest answer may land: creation needs the selection standing
        r.span_req += 1;
        r.apply_span_answer(1, r.span_req, Some(mapped(two_lines(), 0, 5, "new")));
        assert!(r.mapped.is_none(), "no standing selection: the words have nowhere to go");
        r.selection = Some((1, [0.1, 0.1, 0.6, 0.13]));
        r.apply_span_answer(1, r.span_req, Some(mapped(two_lines(), 0, 5, "landed")));
        let landed = r.mapped.as_ref().map(|(_, s)| s.quote.clone()).unwrap_or_default();
        assert_eq!(landed, "landed");
        // a drag that ended while the answer flew is refused too
        r.span_drag = None;
        r.span_req += 1;
        r.apply_span_answer(1, r.span_req, Some(mapped(two_lines(), 0, 9, "late")));
        let last_quote = r.mapped.as_ref().map(|(_, s)| s.quote.clone());
        assert_eq!(last_quote, Some("landed".into()));
    }
}

/// The glide, reproduced headless: a scroll request made mid-pass must
/// move the strip — the library contract the newborn-centering stands on.
#[cfg(test)]
mod strip_glide_probe {
    use egui::style::ScrollAnimation;

    #[test]
    fn a_midpass_scroll_request_centers_the_tile() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            ..Default::default()
        };
        let mut offsets_y = Vec::new();
        for _ in 0..4 {
            let output = ctx.run_ui(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let strip = egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.add_space(2000.0);
                        let (tile, _) =
                            ui.allocate_exact_size(egui::vec2(100.0, 46.0), egui::Sense::click());
                        ui.scroll_to_rect_animation(
                            tile,
                            Some(egui::Align::Center),
                            ScrollAnimation::none(),
                        );
                        ui.add_space(2000.0);
                    });
                    offsets_y.push(strip.state.clamped_offset().y);
                });
            });
            output.drop_without_applying_deltas();
        }
        println!("strip offset per frame: {offsets_y:?}");
        let moved = offsets_y.iter().any(|y| *y > 500.0);
        assert!(moved, "the strip must move when the wish is made: {offsets_y:?}");
        let settled = offsets_y.last().copied().unwrap_or(0.0);
        assert!(settled > 500.0, "the strip must stay scrolled: {offsets_y:?}");
    }

    #[test]
    fn the_film_structure_midpass_request_still_centers() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let mut offsets_y = Vec::new();
        for _ in 0..4 {
            let output = ctx.run_ui(input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    // the film's nesting, exactly: panel inside panel —
                    // inside it the Area, the body scope, the strip
                    egui::CentralPanel::default().show(ui, |ui| {
                        let film = egui::Rect::from_min_size(
                            egui::pos2(980.0, 40.0),
                            egui::vec2(286.0, 740.0),
                        );
                        egui::Area::new(egui::Id::unique("notes-film-layer"))
                            .order(egui::Order::Middle)
                            .fixed_pos(film.min)
                            .show(ui.ctx(), |ui| {
                                ui.scope_builder(
                                    egui::UiBuilder::new()
                                        .id_salt("notes-film-body")
                                        .max_rect(film.shrink2(egui::vec2(6.0, 6.0))),
                                    |ui| {
                                        let strip =
                                            egui::ScrollArea::vertical().show(ui, |ui| {
                                                ui.add_space(2000.0);
                                                let (tile, _) = ui.allocate_exact_size(
                                                    egui::vec2(100.0, 46.0),
                                                    egui::Sense::click(),
                                                );
                                                ui.scroll_to_rect_animation(
                                                    tile,
                                                    Some(egui::Align::Center),
                                                    ScrollAnimation::none(),
                                                );
                                                ui.add_space(2000.0);
                                            });
                                        offsets_y.push(strip.state.clamped_offset().y);
                                    },
                                );
                            });
                    });
                });
            });
            output.drop_without_applying_deltas();
        }
        println!("film structure offsets per frame: {offsets_y:?}");
        let moved = offsets_y.iter().any(|y| *y > 500.0);
        assert!(
            moved,
            "the film-structured strip must move when the wish is made: {offsets_y:?}"
        );
        let settled = offsets_y.last().copied().unwrap_or(0.0);
        assert!(
            settled > 500.0,
            "the film-structured strip must stay scrolled: {offsets_y:?}"
        );
    }
}


#[cfg(test)]
mod wrap_ink_tests {
    use super::*;

    /// The strip's law: a short title stays one line; a long title wraps
    /// into lines that all fit; a single word too wide for the paper takes
    /// a line of its own instead of lying outside it.
    #[test]
    fn long_titles_wrap_at_full_height() {
        let ctx = egui::Context::default();
        let mut result = (0usize, 0usize, false, false);
        let input = egui::RawInput::default();
        let out = ctx.run_ui(input, |ui| {
            let font = FontId::proportional(14.0);
            let short = wrap_ink(ui, "one two", &font, 300.0);
            let long = wrap_ink(
                ui,
                "the long walk home continues forever and ever",
                &font,
                90.0,
            );
            let word = wrap_ink(ui, "supercalifragilisticexpialidocious", &font, 40.0);
            let all_fit = long.iter().chain(short.iter()).all(|l| {
                ui.painter()
                    .layout_no_wrap(l.clone(), font.clone(), Color32::TRANSPARENT)
                    .size()
                    .x
                    <= 90.0
            });
            result = (short.len(), long.len(), word.len() >= 1, all_fit);
        });
        // the context's font-atlas texture deltas must be consumed before
        // it drops — the same one-line omission that has been failing
        // tests/font_smoke.rs on this machine all along
        let mut out = out;
        out.textures_delta.clear();
        let (short_n, long_n, word_ok, all_fit) = result;
        assert_eq!(short_n, 1, "a short title stays a single line");
        assert!(long_n > 1, "a long title wraps onto extra lines");
        assert!(word_ok, "the monster word still lands on paper");
        assert!(all_fit, "every wrapped line fits the runway");
    }
}
