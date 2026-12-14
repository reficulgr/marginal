//! Data model: books, annotations, links. No egui dependency here.

use serde::{Deserialize, Serialize};
use std::path::Path;

// ---------------------------------------------------------------------------
// Book file formats
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BookFormat {
    Pdf,
    Epub,
    Mobi,
    Azw3,
    Fb2,
    Djvu,
    Cbz,
    Other,
}

impl BookFormat {
    pub fn from_path(p: &Path) -> BookFormat {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "pdf" => BookFormat::Pdf,
            "epub" => BookFormat::Epub,
            "mobi" => BookFormat::Mobi,
            "azw3" | "prc" => BookFormat::Azw3,
            "fb2" => BookFormat::Fb2,
            "djvu" | "djv" => BookFormat::Djvu,
            "cbz" => BookFormat::Cbz,
            _ => BookFormat::Other,
        }
    }

    /// Label shown in the UI.
    pub fn label(self) -> &'static str {
        match self {
            BookFormat::Pdf => "PDF",
            BookFormat::Epub => "EPUB",
            BookFormat::Mobi => "MOBI",
            BookFormat::Azw3 => "AZW3",
            BookFormat::Fb2 => "FB2",
            BookFormat::Djvu => "DJVU",
            BookFormat::Cbz => "CBZ",
            BookFormat::Other => "FILE",
        }
    }

    /// Formats this build can actually open and render (M1: PDF only).
    pub fn renderable(self) -> bool {
        matches!(self, BookFormat::Pdf)
    }

    /// Everything we index in a library folder scan.
    pub fn known(self) -> bool {
        !matches!(self, BookFormat::Other)
    }
}

// ---------------------------------------------------------------------------
// Books
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
#[allow(dead_code)] // author/size/mtime feed future metadata UI
pub struct BookMeta {
    pub id: i64,
    /// content sha256 (hex) — the stable identity of a book, sidecar-friendly
    pub fingerprint: String,
    pub path: String,
    pub title: String,
    pub author: Option<String>,
    pub format: BookFormat,
    pub page_count: Option<u32>,
    pub size_bytes: i64,
    pub mtime: i64,
    pub has_thumb: bool,
}

// ---------------------------------------------------------------------------
// Annotations
// ---------------------------------------------------------------------------

pub type AnnotationId = String; // uuid v4

/// Where an annotation is anchored on a page.
/// Coordinates are normalized (0..1) relative to the *rendered page box*,
/// A passage of running text a note is married to: the words (quote),
/// their char range within the page's text layer (pdfium reading order),
/// and one underline quad per rendered line — normalized to the page,
/// top-left origin: [x0, y0, x1, y1] with y0 <= y1.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TextSpan {
    pub start: u32,
    pub end: u32,
    pub lines: Vec<[f32; 4]>,
    pub quote: String,
}

impl TextSpan {
    /// Union bounding box of all line quads, normalized [x0, y0, x1, y1].
    pub fn union(&self) -> [f32; 4] {
        let mut u = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for l in &self.lines {
            u[0] = u[0].min(l[0]);
            u[1] = u[1].min(l[1]);
            u[2] = u[2].max(l[2]);
            u[3] = u[3].max(l[3]);
        }
        u
    }

    /// Post-it pin: the middle of the selected block's bounding box.
    pub fn pin(&self) -> [f32; 2] {
        let u = self.union();
        [(u[0] + u[2]) * 0.5, (u[1] + u[3]) * 0.5]
    }

    /// Marginalia hangs beside the line holding the span's last word.
    pub fn margin_y(&self) -> f32 {
        self.lines
            .last()
            .map(|l| (l[1] + l[3]) * 0.5)
            .unwrap_or(0.5)
    }

    /// Where the marginalia thread lands: the end of the last line —
    /// the last word of the passage.
    pub fn thread_end(&self) -> [f32; 2] {
        self.lines
            .last()
            .map(|l| [l[2], (l[1] + l[3]) * 0.5])
            .unwrap_or([0.5, 0.5])
    }
}

/// so annotations survive zooming and resolution changes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Anchor {
    /// Sticky note: a red pin somewhere on the page plus the card hanging
    /// on the desk beside it (may be fully outside the page rectangle).
    PostIt {
        /// pin position, normalized to the page (0..1) — semantic, shared by views
        x: f32,
        y: f32,
        /// user-placed card position in SINGLE-page view (absent = auto-hang)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<[f32; 2]>,
        /// user-placed card position in SPREAD (book) view (absent = auto-hang)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_s: Option<[f32; 2]>,
        /// user-set card size in px [w, h]; zero/absent = pad default
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<[f32; 2]>,
    },
    /// Marginal note hanging beside the page, at this vertical position.
    Margin { y: f32 },
    /// Post-it married to running text: the pin hovers the span's middle
    /// and is not draggable — it means something; the card still hangs
    /// and drags with its own per-view memory, like any post-it.
    TextPin {
        span: TextSpan,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_s: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<[f32; 2]>,
    },
    /// Marginalia married to running text: hangs beside the line holding
    /// the span's last word, snapped — the margin dot is not draggable.
    TextMargin { span: TextSpan },
    /// Sticky note wired to a place elsewhere in the library: its red pin
    /// sits wherever it likes, the card shows the target page (thumbnail,
    /// label, caption) and clicking the card jumps there.
    ExtPostIt {
        target: LinkTarget,
        /// pin position, normalized to the page (0..1) — draggable
        x: f32,
        y: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_s: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<[f32; 2]>,
    },
    /// Sticky note born from selected words and wired to another page: the
    /// pin hovers the span's middle and is not draggable; the card carries
    /// the passage's typewriter slip plus the target's thumbnail and label.
    ExtTextPin {
        target: LinkTarget,
        span: TextSpan,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_s: Option<[f32; 2]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<[f32; 2]>,
    },
}

impl Anchor {
    /// The kind label the store keeps alongside the anchor JSON.
    pub fn kind(&self) -> &'static str {
        match self {
            Anchor::PostIt { .. } => "postit",
            Anchor::Margin { .. } => "margin",
            Anchor::TextPin { .. } => "textpin",
            Anchor::TextMargin { .. } => "textmargin",
            Anchor::ExtPostIt { .. } => "extpostit",
            Anchor::ExtTextPin { .. } => "exttextpin",
        }
    }

    /// The jump target of an external-page note, if it is one.
    pub fn ext_target(&self) -> Option<&LinkTarget> {
        match self {
            Anchor::ExtPostIt { target, .. } | Anchor::ExtTextPin { target, .. } => Some(target),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Annotation {
    pub id: AnnotationId,
    pub page: u32, // 1-based
    pub anchor: Anchor,
    pub body: String,
    pub color: String,
    pub created_at: i64,
    pub updated_at: i64,
}

// ---------------------------------------------------------------------------
// Link targets
// ---------------------------------------------------------------------------

// Adjacent tagging: internally-tagged newtype variants holding a bare
// string (Annotation / Url) cannot be serialized by serde at all —
// `{"t": "annotation", "v": "<id>"}` is the stable on-disk and sidecar form.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum LinkTarget {
    /// Another annotation, anywhere in the library.
    Annotation(String),
    /// A page of another book (identified by fingerprint — survives moves).
    Page { book: String, page: u32 },
    /// A picture fetched from the web: laid on the desk like a page photo,
    /// its bytes cached in the store (keyed by the address's hash), the
    /// origin address kept here.
    Image { url: String },
    /// A web page: laid as a small 16:9 photo of its front — rendered
    /// indirectly, from the card image (`og:image`) the site publishes for
    /// it; pages without one wear the generic uniform. Cached by the
    /// page's address hash, the address kept here.
    WebPage { url: String },
    /// External resource.
    Url(String),
}

// ---------------------------------------------------------------------------
// Sticky-note colors
// ---------------------------------------------------------------------------

pub const NOTE_COLORS: [(&str, [u8; 3]); 5] = [
    ("yellow", [254, 233, 129]),
    ("pink", [250, 179, 203]),
    ("blue", [167, 213, 245]),
    ("green", [174, 229, 152]),
    ("orange", [250, 197, 142]),
];

/// Lighten a color toward white by fraction t (0..1): paler paper.
pub fn paler(c: [u8; 3], t: f32) -> [u8; 3] {
    [
        (c[0] as f32 + (255.0 - c[0] as f32) * t).min(255.0) as u8,
        (c[1] as f32 + (255.0 - c[1] as f32) * t).min(255.0) as u8,
        (c[2] as f32 + (255.0 - c[2] as f32) * t).min(255.0) as u8,
    ]
}

pub fn note_color_parts(name: &str) -> [u8; 3] {
    NOTE_COLORS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
        .unwrap_or(NOTE_COLORS[0].1)
}

// Returned to duty when the card-colors discussion resumes.
#[allow(dead_code)]
pub fn next_note_color(name: &str) -> String {
    let idx = NOTE_COLORS
        .iter()
        .position(|(n, _)| *n == name)
        .map(|i| (i + 1) % NOTE_COLORS.len())
        .unwrap_or(0);
    NOTE_COLORS[idx].0.to_string()
}

/// A slightly darker variant of a note color, for borders / connectors.
#[allow(dead_code)] // returns with the card-colors pass
pub fn darker_parts(c: [u8; 3], factor: f32) -> [u8; 3] {
    [
        (c[0] as f32 * factor) as u8,
        (c[1] as f32 * factor) as u8,
        (c[2] as f32 * factor) as u8,
    ]
}

// ---------------------------------------------------------------------------
// Bookmark tabs: frosted slip with a colorful tip, sticking on the page's
// top edge. The label runs along the tab; the tip is what a closed book
// shows.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Flag {
    pub id: String,
    pub page: u32, // 1-based
    /// 0..1 along the page width — the tab's centre
    pub x: f32,
    /// a FLAG_COLORS name (the tip)
    pub color: String,
    /// written along the tab; blank = untouched sticker
    pub label: String,
    pub created_at: i64,
    pub updated_at: i64,
}
/// Saturated flag-pack colors — deeper than the note pastels so the tips
/// carry the color story while the body stays frosted.
pub const FLAG_COLORS: [(&str, [u8; 3]); 6] = [
    ("red", [232, 74, 74]),
    ("orange", [245, 145, 55]),
    ("yellow", [242, 200, 56]),
    ("green", [86, 182, 111]),
    ("blue", [70, 150, 225]),
    ("pink", [232, 110, 180]),
];

pub fn flag_rgb(name: &str) -> [u8; 3] {
    FLAG_COLORS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
        .unwrap_or(FLAG_COLORS[0].1)
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod link_target_json_tests {
    use super::*;

    /// All three variants must survive a JSON round trip — this is the seam
    /// that silently refused to serialize (internally-tagged newtype of a
    /// bare string) and made every link insertion fail.
    #[test]
    fn link_targets_round_trip_through_json() {
        for target in [
            LinkTarget::Annotation("8f7b-ann-id".into()),
            LinkTarget::Page { book: "book-fp".into(), page: 12 },
            LinkTarget::Image { url: "https://example.com/pic.png".into() },
            LinkTarget::WebPage { url: "https://example.com/".into() },
            LinkTarget::Url("https://example.com".into()),
        ] {
            let json = serde_json::to_string(&target).expect("serialize LinkTarget");
            let back: LinkTarget = serde_json::from_str(&json).expect("deserialize LinkTarget");
            assert_eq!(back, target, "round trip failed for {json}");
        }
    }

    #[test]
    fn link_target_json_is_tagged_and_readable() {
        let json = serde_json::to_string(&LinkTarget::Annotation("abc".into())).unwrap();
        assert_eq!(json, r#"{"t":"annotation","v":"abc"}"#);
        let json = serde_json::to_string(&LinkTarget::Page { book: "fp".into(), page: 3 }).unwrap();
        assert_eq!(json, r#"{"t":"page","v":{"book":"fp","page":3}}"#);
        let json = serde_json::to_string(&LinkTarget::Image {
            url: "https://example.com/pic.png".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"t":"image","v":{"url":"https://example.com/pic.png"}}"#);
        let json = serde_json::to_string(&LinkTarget::WebPage {
            url: "https://en.wikipedia.org/wiki/Font".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"t":"web_page","v":{"url":"https://en.wikipedia.org/wiki/Font"}}"#
        );
    }
}

#[cfg(test)]
mod ext_anchor_tests {
    use super::*;

    /// External-page notes: both flavors round trip through the anchor
    /// JSON (the store's on-disk form), keep their kind labels distinct,
    /// and answer their target.
    #[test]
    fn ext_anchors_round_trip_and_name_their_target() {
        let target = LinkTarget::Page { book: "some-fp".into(), page: 7 };
        let span = TextSpan {
            start: 5,
            end: 40,
            lines: vec![[0.2, 0.3, 0.8, 0.34]],
            quote: "a link is a promise".into(),
        };
        for anchor in [
            Anchor::ExtPostIt { target: target.clone(), x: 0.3, y: 0.6, card: None, card_s: None, size: None },
            Anchor::ExtTextPin { target: target.clone(), span: span.clone(), card: None, card_s: None, size: None },
        ] {
            let json = serde_json::to_string(&anchor).expect("serialize Anchor");
            let back: Anchor = serde_json::from_str(&json).expect("deserialize Anchor");
            assert_eq!(back, anchor);
            assert!(Anchor::PostIt { x: 0.1, y: 0.1, card: None, card_s: None, size: None }.ext_target().is_none());
            assert_eq!(back.ext_target(), Some(&target));
        }
    }

    #[test]
    fn ext_kinds_are_labeled_for_the_store() {
        let target = LinkTarget::Page { book: "fp".into(), page: 1 };
        let span = TextSpan { start: 0, end: 1, lines: vec![], quote: String::new() };
        assert_eq!(
            Anchor::ExtPostIt { target: target.clone(), x: 0.0, y: 0.0, card: None, card_s: None, size: None }.kind(),
            "extpostit"
        );
        assert_eq!(
            Anchor::ExtTextPin { target, span, card: None, card_s: None, size: None }.kind(),
            "exttextpin"
        );
        // the text-born link pin still hangs on the span's middle
        let span2 = TextSpan { start: 0, end: 4, lines: vec![[0.2, 0.3, 0.8, 0.4]], quote: "q".into() };
        let anchor = Anchor::ExtTextPin {
            target: LinkTarget::Page { book: "x".into(), page: 2 },
            span: span2.clone(),
            card: None, card_s: None, size: None,
        };
        if let Anchor::ExtTextPin { span: s, .. } = &anchor {
            assert_eq!(s.pin(), span2.pin());
        } else {
            panic!("variant changed shape");
        }
    }
}

#[cfg(test)]
mod text_span_tests {
    use super::*;

    #[test]
    fn span_helpers_derive_everything_from_the_lines() {
        let span = TextSpan {
            start: 5,
            end: 99,
            lines: vec![[0.1, 0.2, 0.9, 0.24], [0.1, 0.3, 0.4, 0.34]],
            quote: "the aquarian door".into(),
        };
        // union box spans both lines; the postit pin rides its middle
        assert_eq!(span.union(), [0.1, 0.2, 0.9, 0.34]);
        assert_eq!(span.pin(), [0.5, 0.27]);
        // marginalia hangs beside the LAST line, thread at its end
        assert!((span.margin_y() - 0.32).abs() < 1e-6);
        assert_eq!(span.thread_end(), [0.4, 0.32]);
    }

    #[test]
    fn text_anchors_round_trip_with_stable_tags() {
        let span = TextSpan {
            start: 3,
            end: 40,
            lines: vec![[0.0, 0.1, 1.0, 0.16]],
            quote: "hello".into(),
        };
        let pin = Anchor::TextPin {
            span,
            card: Some([0.2, 0.3]),
            card_s: None,
            size: None,
        };
        let json = serde_json::to_string(&pin).unwrap();
        assert!(json.contains("\"text_pin\""), "{json}");
        assert!(!json.contains("card_s"), "absent options stay absent: {json}");
        let back: Anchor = serde_json::from_str(&json).unwrap();
        assert_eq!(back, pin);

        // old notes keep loading: the two original variants unchanged
        let old: Anchor = serde_json::from_str(
            r#"{"kind":"margin","y":0.25}"#
        )
        .unwrap();
        assert_eq!(old, Anchor::Margin { y: 0.25 });
        let tm: Anchor =
            serde_json::from_str(r#"{"kind":"text_margin","span":{"start":1,"end":2,"lines":[[0.0,0.0,1.0,1.0]],"quote":"q"}}"#)
                .unwrap();
        assert!(matches!(tm, Anchor::TextMargin { .. }));
    }
}
