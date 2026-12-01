//! PDF rendering via pdfium-render. The pdfium shared library is resolved
//! from (1) $MARGINAL_PDFIUM_LIB, (2) <data_dir>/pdfium/libpdfium.so,
//! (3) ./vendor/pdfium/libpdfium.so, (4) system library search path.

use anyhow::{anyhow, bail, Context, Result};
use pdfium_render::prelude::*;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

use crate::store::data_dir;

static INIT: Once = Once::new();
static PDFIUM: OnceLock<Pdfium> = OnceLock::new();

// ===========================================================================
// Off-thread rendering: the UI thread never rasterizes. One worker per
// open book owns a pdfium handle on its own thread (handles don't cross
// threads), answers render jobs sequentially, and reports the document's
// metadata once, immediately after opening. Dropping the job sender ends
// the worker.
// ===========================================================================

/// All pdfium rasterizing shares one lock — the C API is globally
/// single-threaded, so the scan's thumbnails and a render worker must
/// never rasterize at the same instant.
pub static RENDER_MUX: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The metadata the reader needs from a document.
#[derive(Debug, Clone)]
pub struct DocInfo {
    pub page_count: u32,
    /// (1-based page, title); top-level outline entries only
    pub outline: Vec<(u32, String)>,
    /// page sizes in PDF points, 0-based index
    pub sizes: Vec<(f32, f32)>,
}

impl OpenDoc {
    /// Metadata in one pass: page count, outline, and every page's size.
    pub fn info(&self) -> Result<DocInfo> {
        let sizes = (0..self.page_count())
            .map(|i| self.page_size(i))
            .collect::<Result<Vec<_>>>()?;
        Ok(DocInfo {
            page_count: self.page_count(),
            outline: self.outline(),
            sizes,
        })
    }
}

/// One line of the page's text layer, in reading order.
#[derive(Debug, Clone)]
#[allow(dead_code)] // start/end document the span; the desk paints quads
pub struct TextLine {
    /// normalized top-left quad: [x0, y0, x1, y1], 0..1 of the page
    pub quad: [f32; 4],
    /// char index of the line's first/last character (0-based)
    pub start: u32,
    pub end: u32,
}

/// The precise passage beneath a selection: char range, one clipped
/// underline quad per line, and the words themselves.
#[derive(Debug, Clone)]
pub struct MappedSpan {
    pub start: u32,
    pub end: u32,
    pub lines: Vec<[f32; 4]>,
    pub quote: String,
}

pub enum RenderJob {
    /// Rasterize the page (1-based) at this pixel width.
    Page { page: u32, quality: u32 },
    /// The page's text layer as line boxes (1-based).
    Text { page: u32 },
    /// Map a selection: the sweep rectangle plus one patch per touched
    /// text line (already clipped to the sweep's x-extent by the desk).
    Map { page: u32, rect: [f32; 4], patches: Vec<[f32; 4]> },
    /// Refine the ends of a standing selection with mobile-style handles:
    /// the dragged handle's position (normalized page point) maps to the
    /// nearest character boundary, the range is clamped against its twin,
    /// and the whole span answers back. `first`/`last` is the range the
    /// pointer is pulling from.
    Span { page: u32, req: u64, pos: [f32; 2], front: bool, first: u32, last: u32 },
}

#[derive(Debug)]
pub enum RenderResult {
    /// sent once, immediately after the worker opens the document
    Meta(DocInfo),
    Image {
        page: u32,
        quality: u32,
        img: PageImage,
    },
    PageText {
        page: u32,
        lines: Vec<TextLine>,
    },
    Mapped {
        page: u32,
        /// the exact rectangle asked for — answers to superseded
        /// selections are rejected on arrival
        rect: [f32; 4],
        span: Option<MappedSpan>,
    },
    /// The handle-drag answer: the (possibly adjusted) span and range,
    /// or `None` when the range stands unchanged or the page has no
    /// words. Refused on arrival unless `req` is the newest one out —
    /// a lagging pointer frame never re-appears.
    SpanMapped {
        page: u32,
        req: u64,
        span: Option<MappedSpan>,
    },
    Failed {
        page: u32,
        /// true when the book file itself would not open
        open_failed: bool,
    },
}

/// Spawn the render worker for one book. Owns its document handle for the
/// thread's lifetime; answers jobs in arrival order.
pub fn spawn_render_worker(
    path: PathBuf,
) -> (
    std::sync::mpsc::Sender<RenderJob>,
    std::sync::mpsc::Receiver<RenderResult>,
) {
    use std::sync::mpsc;
    let (job_tx, job_rx) = mpsc::channel::<RenderJob>();
    let (done_tx, done_rx) = mpsc::channel::<RenderResult>();
    let _ = std::thread::Builder::new()
        .name("marginal-render".into())
        .spawn(move || {
            let mut doc: Option<OpenDoc> = None;
            while let Ok(job) = job_rx.recv() {
                if doc.is_none() {
                    doc = OpenDoc::open(&path).ok();
                    if let Some(d) = doc.as_ref() {
                        if let Ok(info) = d.info() {
                            let _ = done_tx.send(RenderResult::Meta(info));
                        }
                    }
                    if doc.is_none() {
                        // the file would not open — answer this job and let
                        // the reader's backoff pace the next attempt. The
                        // file may appear (mid-copy, slow mount, wrong
                        // name); a later open recovers the whole book, and
                        // every job always gets an answer.
                        let page = match &job {
                            RenderJob::Page { page, .. } | RenderJob::Text { page, .. }
                            | RenderJob::Map { page, .. } | RenderJob::Span { page, .. } => *page,
                        };
                        let _ = done_tx.send(RenderResult::Failed {
                            page,
                            open_failed: true,
                        });
                        continue;
                    }
                }
                match job {
                    RenderJob::Page { page, quality } => {
                        let r = doc
                            .as_ref()
                            .unwrap()
                            .render(page.saturating_sub(1), quality)
                            .map(|img| RenderResult::Image { page, quality, img })
                            .unwrap_or(RenderResult::Failed {
                                page,
                                open_failed: false,
                            });
                        let _ = done_tx.send(r);
                    }
                    RenderJob::Text { page } => {
                        let r = match doc.as_ref().unwrap().text_lines(page.saturating_sub(1)) {
                            Ok(lines) => RenderResult::PageText { page, lines },
                            Err(_) => RenderResult::Failed {
                                page,
                                open_failed: false,
                            },
                        };
                        let _ = done_tx.send(r);
                    }
                    RenderJob::Map { page, rect, patches } => {
                        // best-effort: empty paper maps to None
                        let span = doc
                            .as_ref()
                            .unwrap()
                            .map_selection(page.saturating_sub(1), &patches)
                            .unwrap_or(None);
                        let _ = done_tx.send(RenderResult::Mapped { page, rect, span });
                    }
                    RenderJob::Span { page, req, pos, front, first, last } => {
                        // best-effort: a pointer with no words near it keeps
                        // the range standing, unmapped
                        let (_, _, span) = doc
                            .as_ref()
                            .unwrap()
                            .span_at_point(page.saturating_sub(1), pos, front, first, last)
                            .unwrap_or((first, last, None));
                        let _ = done_tx.send(RenderResult::SpanMapped { page, req, span });
                    }
                };
            }
        });
    (job_tx, done_rx)
}

/// The answer to a one-off thumbnail render for a foreign book.
pub struct ThumbOut {
    pub fingerprint: String,
    pub page: u32,
    pub quality: u32,
    pub img: Option<PageImage>,
}

/// Render ONE page of a possibly-different book on its own short-lived
/// thread. The main render worker owns its book's document handle for its
/// whole life, so foreign pages cannot ride it — and a thumbnail is a
/// single shot, worth a throwaway thread. Always answers, success or not:
/// the reader shows a placeholder and offers retrial.
pub fn spawn_thumb_worker(
    path: PathBuf,
    fingerprint: String,
    page: u32,
    quality: u32,
) -> std::sync::mpsc::Receiver<ThumbOut> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("marginal-thumb".into())
        .spawn(move || {
            let img = OpenDoc::open(&path)
                .ok()
                .and_then(|d| d.render(page.saturating_sub(1), quality).ok());
            let _ = tx.send(ThumbOut {
                fingerprint,
                page,
                quality,
                img,
            });
        });
    rx
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(p) = std::env::var("MARGINAL_PDFIUM_LIB")
            .or_else(|_| std::env::var("GLOSSA_PDFIUM_LIB")) {
        out.push(PathBuf::from(p));
    }
    out.push(data_dir().join("pdfium").join("libpdfium.so"));
    out.push(crate::store::legacy_data_dir().join("pdfium").join("libpdfium.so"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("libpdfium.so"));
        }
    }
    out.push(PathBuf::from("vendor/pdfium/libpdfium.so"));
    out
}

/// Bind pdfium exactly once, process-wide. Returns `&'static Pdfium` so
/// documents opened from it can be stored anywhere without lifetime games.
pub fn engine() -> Result<&'static Pdfium> {
    INIT.call_once(|| {
        for cand in candidate_paths() {
            if cand.is_file() {
                if let Ok(bindings) = Pdfium::bind_to_library(&cand) {
                    let _ = PDFIUM.set(Pdfium::new(bindings));
                    return;
                }
            }
        }
        // Fall back to a system-wide libpdfium.so if present.
        if let Ok(bindings) = Pdfium::bind_to_system_library() {
            let _ = PDFIUM.set(Pdfium::new(bindings));
        }
    });

    PDFIUM.get().ok_or_else(|| {
        anyhow!(
            "pdfium library not found.\n\
             Run `scripts/fetch-pdfium.sh` to install it into {},\n\
             or set MARGINAL_PDFIUM_LIB (legacy GLOSSA_PDFIUM_LIB also accepted) to the path of libpdfium.so.",
            data_dir().join("pdfium").display()
        )
    })
}

#[derive(Debug)]
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    /// RGBA8, premultiplied not applied — straight alpha, 4 bytes per pixel.
    pub rgba: Vec<u8>,
}

pub struct OpenDoc {
    doc: PdfDocument<'static>,
    #[allow(dead_code)]
    path: PathBuf,
}

impl OpenDoc {
    pub fn open(path: &Path) -> Result<OpenDoc> {
        let pdfium = engine()?;
        let doc = pdfium
            .load_pdf_from_file(path, None)
            .with_context(|| format!("opening PDF {}", path.display()))?;
        Ok(OpenDoc {
            doc,
            path: path.to_path_buf(),
        })
    }

    pub fn page_count(&self) -> u32 {
        self.doc.pages().len() as u32
    }

    /// Embedded outline ("bookmarks" tree): top-level entries only,
    /// as (1-based page number, title).
    pub fn outline(&self) -> Vec<(u32, String)> {
        let count = self.doc.pages().len() as i32;
        let mut out = Vec::new();
        for bm in self.doc.bookmarks().iter() {
            let title = bm.title().unwrap_or_default().trim().to_string();
            if title.is_empty() {
                continue;
            }
            let Some(dest) = bm.destination() else { continue };
            let Ok(idx) = dest.page_index() else { continue };
            let page = (idx.clamp(0, count - 1) + 1) as u32;
            out.push((page, title));
        }
        out
    }

    /// Page size in PDF points (1 pt = 1/72").
    pub fn page_size(&self, page_index: u32) -> Result<(f32, f32)> {
        let pages = self.doc.pages();
        let page = pages.get(page_index as i32)?;
        Ok((page.width().value, page.height().value))
    }

    /// Render one page (0-based) at the given pixel width, keeping aspect.
    /// Serialized across every thread that rasterizes (pdfium's C API is
    /// globally single-threaded).
    pub fn render(&self, page_index: u32, width_px: u32) -> Result<PageImage> {
        let _g = RENDER_MUX.lock();
        let (w_pts, h_pts) = self.page_size(page_index)?;
        if w_pts <= 0.0 || h_pts <= 0.0 {
            bail!("page {} has zero size", page_index + 1);
        }
        let w_px = (width_px.max(8)) as i32;
        let h_px = (w_px as f32 * h_pts / w_pts).round().max(8.0) as i32;

        let config = PdfRenderConfig::new()
            .set_target_width(w_px)
            .set_target_height(h_px);

        let pages = self.doc.pages();
        let page = pages.get(page_index as i32)?;
        let bitmap = page
            .render_with_config(&config)
            .context("rendering page")?;

        let width = bitmap.width().max(1) as u32;
        let height = bitmap.height().max(1) as u32;
        Ok(PageImage {
            width,
            height,
            rgba: bitmap.as_rgba_bytes(),
        })
    }

    /// Line boxes of the page's text layer, in reading order, normalized
    /// to the page (top-left origin). Empty for scans without a text
    /// layer — those pages keep the click-to-place anchor mode.
    pub fn text_lines(&self, page_index: u32) -> Result<Vec<TextLine>> {
        let _g = RENDER_MUX.lock();
        let (w, h) = self.page_size(page_index)?;
        let page = self.doc.pages().get(page_index as i32)?;
        let text = page.text()?;
        let mut lines = Vec::new();
        for seg in text.segments().iter() {
            let cs: Vec<usize> = seg
                .chars()?
                .iter()
                .map(|c| c.index())
                .collect();
            let (Some(start), Some(end)) = (cs.first().copied(), cs.last().copied()) else {
                continue;
            };
            lines.push(TextLine {
                quad: norm_rect(seg.bounds(), w, h),
                start: start as u32,
                end: end as u32,
            });
        }
        Ok(lines)
    }

    /// The precise passage beneath a selection. The UI already knows which
    /// text lines the sweep touched; it sends one patch per line, clipped
    /// to the sweep's x-extent, and each patch maps to its exact boundary
    /// characters — the union range is re-partitioned by pdfium into
    /// per-line rects clipped to the selection bounds. Empty paper maps
    /// to `None`.
    pub fn map_selection(&self, page_index: u32, patches: &[[f32; 4]]) -> Result<Option<MappedSpan>> {
        let _g = RENDER_MUX.lock();
        let (w, h) = self.page_size(page_index)?;
        let page = self.doc.pages().get(page_index as i32)?;
        let text = page.text()?;
        let mut first: Option<usize> = None;
        let mut last: Option<usize> = None;
        for p in patches {
            let pdf_rect = PdfRect::new(
                PdfPoints::new((1.0 - p[3]) * h),
                PdfPoints::new(p[0] * w),
                PdfPoints::new((1.0 - p[1]) * h),
                PdfPoints::new(p[2] * w),
            );
            let chars: Vec<usize> = match text.chars_inside_rect(pdf_rect) {
                Ok(cs) => cs.iter().map(|c| c.index()).collect(),
                Err(_) => continue,
            };
            let (Some(a), Some(b)) = (chars.first().copied(), chars.last().copied()) else {
                continue;
            };
            first = Some(first.map_or(a, |f| f.min(a)));
            last = Some(last.map_or(b, |l| l.max(b)));
        }
        let (Some(first), Some(last)) = (first, last) else {
            return Ok(None);
        };
        if last < first {
            return Ok(None);
        }
        Ok(mapped_range(&text, w, h, first, last))
    }

    /// The handle-drag mapping: a dragged selection handle's position maps
    /// to the nearest character boundary on the page's text layer, the
    /// range is clamped so a handle never passes its twin, and an adjusted
    /// range maps fresh. `pos` is a normalized page point (top-left
    /// origin); `front` selects the end being pulled. Answers the adjusted
    /// range plus its span — `None` span when nothing changed or the page
    /// has no words to move through.
    pub fn span_at_point(
        &self,
        page_index: u32,
        pos: [f32; 2],
        front: bool,
        first: u32,
        last: u32,
    ) -> Result<(u32, u32, Option<MappedSpan>)> {
        let _g = RENDER_MUX.lock();
        let (w, h) = self.page_size(page_index)?;
        let page = self.doc.pages().get(page_index as i32)?;
        let text = page.text()?;
        let Some((nf, nl)) = nearest_range(&text, pos, w, h, front, first, last) else {
            return Ok((first, last, None));
        };
        let span = if (nf, nl) == (first, last) {
            None // unchanged: the desk keeps what it already shows
        } else {
            mapped_range(&text, w, h, nf as usize, nl as usize)
        };
        Ok((nf, nl, span))
    }

    /// The page's words, paired with the boxes the desk paints — the text
    /// layer as (text, normalized quad) per line, reading order (0-based
    /// page index, like every other call here). marginal-mcp serves page
    /// text and text search through this; the GUI itself never needs it.
    /// Empty for scans without a text layer.
    #[allow(dead_code)] // marginal-mcp's reading of pages
    pub fn line_texts(&self, page_index: u32) -> Result<Vec<(String, [f32; 4])>> {
        let _g = RENDER_MUX.lock();
        let (w, h) = self.page_size(page_index)?;
        let page = self.doc.pages().get(page_index as i32)?;
        let text = page.text()?;
        let mut out = Vec::new();
        for seg in text.segments().iter() {
            let t = seg.text();
            if t.trim().is_empty() {
                continue; // image blocks and blank runs are not words
            }
            out.push((t, norm_rect(seg.bounds(), w, h)));
        }
        Ok(out)
    }
}

/// A pdf-space rectangle (y-up) as a normalized top-left quad.
fn norm_rect(r: PdfRect, w: f32, h: f32) -> [f32; 4] {
    let q = r.to_quad_points();
    let x0 = (q.left().value / w).clamp(0.0, 1.0);
    let x1 = (q.right().value / w).clamp(0.0, 1.0);
    let y0 = (1.0 - q.top().value / h).clamp(0.0, 1.0);
    let y1 = (1.0 - q.bottom().value / h).clamp(0.0, 1.0);
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// The span for a standing char range, end indices inclusive: one clipped
/// underline quad per line (pdfium re-partitions the range) plus the words
/// themselves. The mapping heart shared by the sweep's patches and the
/// handles' pointed ranges alike.
fn mapped_range(text: &PdfPageText, w: f32, h: f32, first: usize, last: usize) -> Option<MappedSpan> {
    let count = last - first + 1;
    let mut lines = Vec::new();
    let mut quote = String::new();
    for seg in text.segments_subset(first, count).iter() {
        lines.push(norm_rect(seg.bounds(), w, h));
        quote.push_str(&seg.text());
    }
    Some(MappedSpan {
        start: first as u32,
        end: last as u32,
        lines,
        quote: quote.chars().take(2000).collect(),
    })
}

/// The adjusted char range when a selection handle lands on `pos`
/// (normalized page point): choose the line — the text segment whose band
/// holds the pointer, columns split apart by the nearest x-range — then
/// walk that line's characters by box midpoints. Pulling the front edge
/// includes the character the handle has reached; the back edge stops
/// before it. Neither end may pass its twin, so the handles never cross.
fn nearest_range(
    text: &PdfPageText,
    pos: [f32; 2],
    w: f32,
    h: f32,
    front: bool,
    first: u32,
    last: u32,
) -> Option<(u32, u32)> {
    // the page's lines in reading order (pdf-space), with char extents
    let mut segs: Vec<(PdfRect, usize, usize)> = Vec::new();
    for seg in text.segments().iter() {
        let cs: Vec<usize> = seg.chars().ok()?.iter().map(|c| c.index()).collect();
        let (Some(s), Some(e)) = (cs.first().copied(), cs.last().copied()) else {
            continue;
        };
        segs.push((seg.bounds(), s, e));
    }
    if segs.is_empty() {
        return None;
    }
    let px = (pos[0].clamp(0.0, 1.0)) as f32 * w;
    let py = (1.0 - pos[1].clamp(0.0, 1.0)) as f32 * h;

    let band_dist = |r: &PdfRect| -> f32 {
        let (lo, hi) = (r.bottom().value, r.top().value);
        if lo <= py && py <= hi {
            0.0
        } else if py < lo {
            lo - py
        } else {
            py - hi
        }
    };
    let x_dist = |r: &PdfRect| -> f32 {
        let (lo, hi) = (r.left().value, r.right().value);
        if lo <= px && px <= hi {
            0.0
        } else if px < lo {
            lo - px
        } else {
            px - hi
        }
    };
    let chosen = segs
        .iter()
        .min_by(|a, b| {
            // the band decides first; within a band (columns), the x-range
            (band_dist(&a.0), x_dist(&a.0))
                .partial_cmp(&(band_dist(&b.0), x_dist(&b.0)))
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
    let s = chosen.1;
    let e = chosen.2;

    // the line's character boxes by x
    let mut mids: Vec<f32> = Vec::new();
    for c in text.chars().iter() {
        let i = c.index();
        if i < s {
            continue;
        }
        if i > e {
            break;
        }
        let Ok(r) = c.loose_bounds() else { continue };
        mids.push((r.left().value + r.right().value) * 0.5);
    }
    if mids.is_empty() {
        return None; // no usable boxes: the range stands
    }
    let boundary = if front {
        mids.iter().position(|m| px < *m).map_or(e + 1, |i| s + i)
    } else {
        mids.iter().rposition(|m| px >= *m).map_or(s.saturating_sub(1), |i| s + i)
    } as u32;
    // the pulled end moves; it clamps at its twin
    if front {
        Some((boundary.min(last), last))
    } else {
        Some((first, boundary.max(first)))
    }
}

/// Thumbnail + page count in one pass (for the scan worker).
pub fn thumbnail_png(path: &Path, width_px: u32) -> Result<(Vec<u8>, u32)> {
    let doc = OpenDoc::open(path)?;
    let count = doc.page_count();
    let img = doc.render(0, width_px)?;
    let png = rgba_to_png(&img)?;
    Ok((png, count))
}

pub fn rgba_to_png(img: &PageImage) -> Result<Vec<u8>> {
    let im = image::RgbaImage::from_raw(img.width, img.height, img.rgba.clone())
        .ok_or_else(|| anyhow!("rendered buffer size mismatch"))?;
    let mut buf = Cursor::new(Vec::new());
    im.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod text_mapping_tests {
    use super::*;

    #[test]
    fn pdf_space_flips_to_top_left_screen_space() {
        // a page 100 wide, 200 tall: a band hugging the pdf TOP edge
        let r = PdfRect::new(
            PdfPoints::new(190.0), // bottom (y-up)
            PdfPoints::new(10.0),
            PdfPoints::new(196.0), // top
            PdfPoints::new(90.0),
        );
        let q = norm_rect(r, 100.0, 200.0);
        // top edge (pdf y=196) becomes screen y=(1-196/200)=0.02
        assert!((q[0] - 0.10).abs() < 1e-6);
        assert!((q[1] - 0.02).abs() < 1e-6);
        assert!((q[2] - 0.90).abs() < 1e-6);
        assert!((q[3] - 0.05).abs() < 1e-6);
        // y0 stays above y1 (top-left origin), x0 < x1 — a quads contract
        assert!(q[1] < q[3] && q[0] < q[2]);
    }

    /// End to end against pdfium, when the engine and python are both
    /// present: a synthetic book whose words and addresses we know exactly
    /// (scripts/make-test-pdf.py, Helvetica, no ligatures or tricks). The
    /// handles must land on the line the pointer rides, split by the box
    /// midpoints, and never cross their twin. Skips silently on a bare box
    /// — cargo test must stay green wherever it runs.
    #[test]
    fn the_handle_lands_on_the_line_and_splits_at_the_midpoint() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let script = manifest.join("scripts").join("make-test-pdf.py");
        if !script.is_file() {
            return; // repo trimmed: nothing to build from
        }
        let dir = std::env::temp_dir().join(format!(
            "marg-spantest-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("probe.pdf");
        let out = std::process::Command::new("python3")
            .arg(&script)
            .arg(pdf.to_str().unwrap())
            .arg("SpanProbe")
            .output();
        let Ok(o) = out else { return }; // no python3: skip
        if !o.status.success() {
            panic!("make-test-pdf.py failed: {}", String::from_utf8_lossy(&o.stderr));
        }
        if engine().is_err() {
            return; // no pdfium on the box: skip
        }
        let doc = OpenDoc::open(&pdf).unwrap();
        let lines = doc.text_lines(0).unwrap();
        // paragraph line two of page 1, by its exact script words:
        // "understand things that are true, for if the things be false,"
        let texts = doc.line_texts(0).unwrap();
        let (_, tq) = texts
            .iter()
            .find(|(t, _)| t.contains("understand"))
            .expect("the synthetic book says: understand things that are true")
            .clone();
        let tl = lines
            .iter()
            .find(|l| (l.quad[0] - tq[0]).abs() < 1e-6 && (l.quad[1] - tq[1]).abs() < 1e-6)
            .expect("the line box pairs with its words");
        // pointer mid-line, front end pulled toward it
        let mid = [tl.quad[0] + 0.45 * (tl.quad[2] - tl.quad[0]),
                   tl.quad[1] + 0.5 * (tl.quad[3] - tl.quad[1])];
        let (nf, nl, span) = doc
            .span_at_point(0, mid, true, tl.start + 2, tl.end)
            .unwrap();
        // the boundary lands inside the line's words, never past its twin
        assert!(nf > tl.start, "the mid-line pointer moved the start past the line's head");
        assert!(nf <= nl && nl <= tl.end, "the twin stands unpassed: ({nf},{nl}) vs line ({},{})", tl.start, tl.end);
        let span = span.expect("mid-line words changed the range, so a span answers");
        assert_eq!(span.start, nf);
        assert_eq!(span.end, nl);
        // the words are the line's own, from the boundary the pointer chose
        // to the line's end — the pulled range's exact tail
        let full = texts.iter().find(|(t, _)| t.contains("understand")).unwrap().0.clone();
        assert!(full.ends_with(&span.quote), "the words are the line's tail: {:?} of {:?}", span.quote, full);
        assert!(span.quote.contains("true"), "the pointer pulled real words: {:?}", span.quote);
        // the full line maps exactly for both pull directions: the cur range
        // starts one in, so the left-edge grab is a real change — an unchanged
        // ask answers None by design (the desk keeps what it already shows)
        let (_, _, whole) = doc
            .span_at_point(0, [tl.quad[0], tl.quad[3]], true, tl.start + 1, tl.end)
            .unwrap();
        let whole = whole.expect("a left-edge grab includes the line from its head");
        assert_eq!(whole.start, tl.start);
        assert_eq!(whole.end, tl.end);
        assert_eq!(whole.lines.len(), 1, "one line, one underline quad");
        // and the clamp: pulling the front past the twin stops AT the twin
        let far = [0.99, mid[1]];
        let (nf, _, _) = doc.span_at_point(0, far, true, tl.start, tl.end).unwrap();
        assert_eq!(nf, tl.end, "the handle may never cross its twin");
    }
}
