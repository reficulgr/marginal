//! Web images: a picture pasted by URL becomes a destination of its own.
//! Fetching happens off the UI thread (ehttp), the response is verified to
//! be a real image by its bytes — magic signature and a full decode, never
//! just headers — then handed to the store's cache. After that a URL never
//! needs the network again. Nothing here touches egui.

use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};

/// The largest HTTP body accepted for one picture (32 MiB): the reader pays
/// bytes but a server gone wild must not eat the desk.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The largest decoded picture accepted (~64 megapixels).
pub const MAX_PIXELS: u64 = 64_000_000;

/// A fetched, verified image: the encoded bytes as they arrived (the cache
/// keeps these) and the format's short label. The byte payload was checked
/// against the caps before this is handed out.
#[derive(Clone, Debug)]
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub kind: String,
}

/// sha256 of the URL — the store's cache key for one picture's bytes.
pub fn url_hash(url: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    hex::encode(h.finalize())
}

/// Accept only the schemes the web speaks: trim the clipboard's edges,
/// lowercase the scheme, require http/https — a `file:`, `data:` or plain
/// word does not pass. Returns the address as it will be stored and hashed.
pub fn normalize(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = t.split_once(':')?;
    let lower = scheme.to_ascii_lowercase();
    if !matches!(lower.as_str(), "http" | "https") {
        return None;
    }
    Some(format!("{lower}:{rest}"))
}

/// Ask the network for the picture. The callback runs on the fetch thread
/// (ehttp spawns it) — the caller decides how the answer travels home; the
/// reader will keep its answers in channels, like its pdfium renders.
pub fn fetch(url: &str, on_done: impl 'static + Send + FnOnce(ehttp::Result<Fetched>)) {
    if normalize(url).is_none() {
        on_done(Err(format!("not a web address: {url}")));
        return;
    }
    ehttp::fetch(ehttp::Request::get(url), move |result| {
        on_done(match result {
            Err(e) => Err(e),
            Ok(response) => response_to_fetched(&response),
        })
    });
}

fn response_to_fetched(response: &ehttp::Response) -> ehttp::Result<Fetched> {
    if !response.ok {
        return Err(format!("HTTP {}", response.status));
    }
    verify(response.bytes.clone()).map_err(|e| format!("{e}"))
}

/// Check a byte payload is a real picture (by its bytes, not by what the
/// server claimed) and bound its size — this is what the cache stores.
pub fn verify(bytes: Vec<u8>) -> Result<Fetched> {
    if bytes.len() > MAX_BYTES {
        return Err(anyhow!(
            "too large: {} bytes (the cap is {})",
            bytes.len(),
            MAX_BYTES
        ));
    }
    let format = image::guess_format(&bytes).map_err(|e| anyhow!("not an image: {e}"))?;
    let decoded = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| anyhow!("reading the picture failed: {e}"))?
        .decode()
        .map_err(|e| anyhow!("not a decodable image: {e}"))?;
    let (w, h) = (decoded.width(), decoded.height());
    if w == 0 || h == 0 {
        return Err(anyhow!("the picture is empty"));
    }
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err(anyhow!("too large: {w}×{h} pixels (the cap is ~64 MP)"));
    }
    Ok(Fetched {
        bytes,
        kind: kind_label(format).to_owned(),
    })
}

/// The short host line a caption strip reads: the address between the
/// scheme and the first path mark — `example.com` from its picture URL.
pub fn host_of(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url);
    let host = rest
        .split(['/', '?', '#', ':'])
        .next()
        .unwrap_or(rest);
    host.trim().to_string()
}

// ======================================================================
// Web pages
// ======================================================================

/// The largest HTML page we will read while hunting for its card image.
pub const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;

/// The card keys, best first: the secure og one, the og one, then the
/// twitter twins. An element's rank is its first matching key, so
/// `og:image:secure_url` wins over plain `og:image` on the same element.
const CARD_KEYS: [&str; 4] =
    ["og:image:secure_url", "og:image", "twitter:image:src", "twitter:image"];

/// A page's card image, as the site itself publishes it: the address in an
/// `og:image` (then the twitter twin) meta tag. Content-first and
/// property-first orderings both count; the first best match wins.
pub fn card_image_url(html: &str) -> Option<String> {
    let mut found: Option<(usize, String)> = None;
    for el in html.split('<') {
        if !el.contains("og:image") && !el.contains("twitter:image") {
            continue;
        }
        let lower = el.to_ascii_lowercase();
        let Some(rank) = CARD_KEYS.iter().position(|k| lower.contains(k)) else {
            continue;
        };
        let Some(mut raw) = attr_content(el) else { continue };
        if raw.is_empty() {
            continue;
        }
        // a noscript twin often repeats the card with &amp;-style escapes
        for (from, to) in [
            ("&amp;", "&"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&#x27;", "'"),
            ("&lt;", "<"),
            ("&gt;", ">"),
        ] {
            if raw.contains(from) {
                raw = raw.replace(from, to);
            }
        }
        let (rank, url) = match found {
            // first occurrence at a rank already found wins: the <head> is
            // read before the body's repetitions
            Some((r, u)) if r <= rank => (r, u),
            _ => (rank, raw),
        };
        found = Some((rank, url));
    }
    found.map(|(_, url)| url)
}

/// The `content="…"` value of one element (the text after the tag's `<`).
fn attr_content(el: &str) -> Option<String> {
    let lower = el.to_ascii_lowercase();
    let at = lower.find("content")? + "content".len();
    let after = el[at..].trim_start();
    let after = after.strip_prefix('=')?;
    let after = after.trim_start();
    let quote = after.chars().next()?;
    let quote = if quote == '"' || quote == '\'' { quote } else { return None };
    let val = after
        .get(1..)?
        .split(quote)
        .next()?
        .trim()
        .to_string();
    Some(val)
}

/// An og:image address as the page itself wrote it: absolute, scheme-less
/// (`//cdn.example/x.png`), page-rooted (`/x.png`) or path-relative — each
/// resolved against the page, so the fetch has somewhere to go.
pub fn resolve_against(page_url: &str, src: &str) -> Option<String> {
    let s = src.trim();
    if s.is_empty() || s.len() > 2048 || s.chars().any(char::is_whitespace) {
        return None;
    }
    if s.starts_with("data:") {
        return None;
    }
    if s.contains("://") {
        // absolute — but only the web speaks here (an ftp: src never lands)
        return normalize(s);
    }
    let (scheme, rest) = page_url.split_once("://")?;
    if let Some(rest) = s.strip_prefix("//") {
        return normalize(&format!("{scheme}://{rest}"));
    }
    let host = rest.split(['/', '?', '#']).next()?;
    if let Some(path) = s.strip_prefix('/') {
        return normalize(&format!("{scheme}://{host}/{path}"));
    }
    // path-relative: against the page's own directory
    let dir = rest
        .split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d))
        .unwrap_or("");
    normalize(&format!("{scheme}://{dir}/{s}"))
}

/// Ask the network for a page's front, by its published card: GET the page
/// (plain text — no browser engine anywhere), pull its og:image, GET that
/// picture, verify it. Both round trips ride one worker thread.
pub fn fetch_page_card(
    url: &str,
    on_done: impl 'static + Send + FnOnce(ehttp::Result<Fetched>),
) {
    if normalize(url).is_none() {
        on_done(Err(format!("not a web address: {url}")));
        return;
    }
    let u = url.to_owned();
    std::thread::spawn(move || {
        on_done(page_card_blocking(&u));
    });
}

fn page_card_blocking(page_url: &str) -> ehttp::Result<Fetched> {
    let page = ehttp::fetch_blocking(&ehttp::Request::new(
        ehttp::Method::GET,
        page_url,
        &[
            ("Accept", "text/html,application/xhtml+xml"),
            // the body must remain findable text; no compression games
            ("Accept-Encoding", "identity"),
        ],
    ))?;
    if !page.ok {
        return Err(format!("HTTP {}", page.status));
    }
    if page.bytes.len() > MAX_PAGE_BYTES {
        return Err(format!(
            "page too large: {} bytes (the cap is {})",
            page.bytes.len(),
            MAX_PAGE_BYTES
        ));
    }
    let body = String::from_utf8_lossy(&page.bytes);
    let Some(src) = card_image_url(&body) else {
        return Err(
            "no card image (og:image) — the site publishes no picture of its front".into(),
        );
    };
    let Some(img_url) = resolve_against(page_url, &src) else {
        return Err("the card image's address is not a fetchable web address".into());
    };
    let shot = ehttp::fetch_blocking(&ehttp::Request::get(img_url))?;
    if !shot.ok {
        return Err(format!("HTTP {} fetching the card image", shot.status));
    }
    verify(shot.bytes).map_err(|e| format!("{e}"))
}

/// The fetched picture decoded to ready RGBA pixels — what an egui texture
/// paints (a gif lands as its first frame).
pub fn to_rgba(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>)> {
    let img = image::load_from_memory(bytes)?;
    let img = img.to_rgba8();
    Ok((
        img.width() as usize,
        img.height() as usize,
        img.into_raw(),
    ))
}

fn kind_label(format: image::ImageFormat) -> &'static str {
    match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpeg",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Bmp => "bmp",
        image::ImageFormat::Tiff => "tiff",
        image::ImageFormat::Ico => "ico",
        image::ImageFormat::Tga => "tga",
        image::ImageFormat::Pnm => "pnm",
        _ => "image",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    fn png_bytes(w: u32, h: u32, color: [u8; 3]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        encoder
            .write_image(
                &color.repeat((w * h) as usize),
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        out
    }

    #[test]
    fn only_the_web_passes() {
        assert_eq!(
            normalize(" https://example.com/pic.png "),
            Some("https://example.com/pic.png".into())
        );
        assert_eq!(
            normalize("HTTP://EXAMPLE.COM/PIC.PNG"),
            Some("http://EXAMPLE.COM/PIC.PNG".into())
        );
        assert_eq!(normalize(""), None);
        assert_eq!(normalize("example.com/pic.png"), None);
        assert_eq!(normalize("ftp://example.com/pic.png"), None);
        assert_eq!(normalize("file:///etc/passwd"), None);
        assert_eq!(normalize("data:image/png;base64,AAAA"), None);
        assert_eq!(normalize("not a url"), None);
    }

    #[test]
    fn the_hash_identifies_the_url() {
        assert_eq!(url_hash("https://a.png"), url_hash("https://a.png"));
        assert_ne!(url_hash("https://a.png"), url_hash("https://b.png"));
        assert_eq!(url_hash("http://x").len(), 64, "hex sha256");
    }

    /// A real picture is verified with its format and pixel size; an HTML
    /// error page, a random blob and a lie of any size are all refused.
    #[test]
    fn verify_separates_pictures_from_noise() {
        let f = verify(png_bytes(3, 2, [10, 20, 30])).unwrap();
        assert_eq!(f.kind, "png");

        assert!(verify(b"<html><body>404 gone</body></html>".to_vec()).is_err());
        assert!(verify(vec![0, 1, 2, 3, 4, 5]).is_err());
        assert!(verify(Vec::new()).is_err());
    }

    /// The size gates: a payload above MAX_BYTES is refused before any
    /// decoding, whatever it contains.
    #[test]
    fn verify_bounds_the_size() {
        assert!(verify(vec![0xff; MAX_BYTES + 1]).is_err());
        // the decoded bound, not the byte bound: a small flat png stays
        // legal, and its pixels land ready for paint at exactly 4×4 RGBA
        let small = verify(png_bytes(4, 4, [0, 0, 0])).unwrap();
        assert_eq!(
            to_rgba(&small.bytes).unwrap(),
            (4, 4, [0, 0, 0, 255].repeat(16))
        );
    }

    // -- web pages ==============================================================

    #[test]
    fn the_og_meta_tags_hand_over_their_card() {
        // the classic, property-first
        assert_eq!(
            card_image_url(r#"<meta property="og:image" content="https://a/x.png">"#),
            Some("https://a/x.png".into())
        );
        // content-first (WordPress writes it this way), with self-closing
        assert_eq!(
            card_image_url(
                r#"<meta content="https://b/y.jpg" name="og:image" property="og:image"/>"#
            ),
            Some("https://b/y.jpg".into())
        );
        // single quotes, escaped ampersands
        assert_eq!(
            card_image_url(
                "<meta property='og:image' content='https://c/z.png?a=1&amp;b=2'>"
            ),
            Some("https://c/z.png?a=1&b=2".into())
        );
    }

    /// The secure og key wins over plain og:image, which wins over the
    /// twitter twins; the head's first answer beats body repetitions.
    #[test]
    fn the_card_keys_rank() {
        let secure = card_image_url(
            r#"<meta property="og:image" content="https://a/plain.png">
               <meta property="og:image:secure_url" content="https://a/secure.png">"#,
        );
        assert_eq!(secure, Some("https://a/secure.png".into()));

        let twitter_only = card_image_url(
            r#"<html><body><meta name="twitter:image" content="https://t/t.png"></body></html>"#,
        );
        assert_eq!(twitter_only, Some("https://t/t.png".into()));
    }

    #[test]
    fn og_extraction_first_match_wins_within_a_rank() {
        let head_first = card_image_url(
            r#"<meta property="og:image" content="https://a/first.png">
               <meta property="og:image" content="https://a/second.png">"#,
        );
        assert_eq!(head_first, Some("https://a/first.png".into()));
    }

    #[test]
    fn a_page_without_a_card_answers_none() {
        assert_eq!(card_image_url("<html><body>plain text, no meta at all</body></html>"), None);
        assert_eq!(card_image_url(""), None);
        // a property without a content never lies its way in
        assert_eq!(
            card_image_url(r#"<meta property="og:image" title="https://x.png">"#),
            None
        );
    }

    #[test]
    fn every_card_address_style_resolves() {
        assert_eq!(
            resolve_against("https://en.wikipedia.org/wiki/Font", "https://pics.example/x.png"),
            Some("https://pics.example/x.png".into())
        );
        assert_eq!(
            resolve_against("https://a.b/pages/one", "//static.a.b/card.png"),
            Some("https://static.a.b/card.png".into())
        );
        assert_eq!(
            resolve_against("https://a.b/pages/one", "/img/card.png"),
            Some("https://a.b/img/card.png".into())
        );
        assert_eq!(
            resolve_against("https://a.b/pages/one", "img/card.png"),
            Some("https://a.b/pages/img/card.png".into())
        );
        assert_eq!(
            resolve_against("https://a.b/", "card.png"),
            Some("https://a.b/card.png".into())
        );
        assert_eq!(
            resolve_against("https://a.b/x?q=1", "/c.png"),
            Some("https://a.b/c.png".into())
        );
    }

    #[test]
    fn nonweb_cards_refuse() {
        assert_eq!(resolve_against("https://a.b/x", "data:image/png;base64,AAAA"), None);
        assert_eq!(resolve_against("https://a.b/x", "ftp://a.b/c.png"), None);
        assert_eq!(resolve_against("https://a.b/x", ""), None);
        assert_eq!(resolve_against("https://a.b/x", "  spaced out.png "), None);
    }

    /// The host line: what the strip reads for a page note.
    #[test]
    fn host_of_names_the_origin() {
        assert_eq!(host_of("https://en.wikipedia.org/wiki/Font"), "en.wikipedia.org");
        assert_eq!(host_of("http://a.b:8080/x"), "a.b");
        assert_eq!(host_of("a.b/x"), "a.b");
    }
}
