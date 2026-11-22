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
                            | RenderJob::Map { page, .. } => *page,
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
        let count = last - first + 1;
        let mut lines = Vec::new();
        let mut quote = String::new();
        for seg in text.segments_subset(first, count).iter() {
            lines.push(norm_rect(seg.bounds(), w, h));
            quote.push_str(&seg.text());
        }
        Ok(Some(MappedSpan {
            start: first as u32,
            end: last as u32,
            lines,
            quote: quote.chars().take(2000).collect(),
        }))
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
}
