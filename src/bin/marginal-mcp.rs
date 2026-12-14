//! marginal-mcp — the library, its words and its notes, over MCP.
//!
//! A read-only Model Context Protocol server (stdio, newline-delimited
//! JSON-RPC, hand-rolled on serde_json — no SDK) so agents such as
//! OpenCode can read everything in your library: the books' words and
//! the notes, marginalia, bookmarks and links built on top of them.
//! The GUI needs no changes and may run at the same time; this process
//! writes nothing, anywhere.
//!
//!     marginal-mcp [--db path/to/marginal.db]
//!
//! The `book` argument everywhere takes the book's fingerprint, its
//! title (a fragment, case-insensitive; ambiguous answers list the
//! candidates), or its numeric id. Text tools need the same pdfium the
//! app uses ($MARGINAL_PDFIUM_LIB or <data_dir>/pdfium/libpdfium.so);
//! the tools that only read the database work without it.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

#[path = "../model.rs"]
#[allow(dead_code)]
mod model;

#[path = "../store.rs"]
#[allow(dead_code)]
mod store;

#[path = "../pdf.rs"]
#[allow(dead_code)]
mod pdf;

const PAGE_TEXT_CAP: usize = 20_000;
const RANGE_MAX_PAGES: usize = 100;
const RANGE_CAP: usize = 40_000;
const TEXT_SEARCH_HITS: usize = 50;
const NOTES_SEARCH_CAP: usize = 100;
const PROTOCOL_VERSION: &str = "2025-06-18";

struct Srv {
    store: store::Store,
}

// ===========================================================================
// Protocol: newline-delimited JSON-RPC over stdio
// ===========================================================================

fn send(envelope: Value) {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "{envelope}");
    let _ = out.flush();
}

fn envelope(id: Value, body: Value) -> Value {
    let mut v = json!({"jsonrpc": "2.0", "id": id});
    if body.get("code").is_some() {
        v["error"] = body;
    } else {
        v["result"] = body;
    }
    v
}

fn serve(srv: &Srv) {
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg = match serde_json::from_str::<Value>(&line) {
            Ok(v) => v,
            Err(e) => {
                send(envelope(
                    Value::Null,
                    json!({"code": -32700, "message": format!("parse error: {e}")}),
                ));
                continue;
            }
        };
        // A request has an id; MCP ids are string or number. Null ids and
        // the missing ones are notifications: never answered.
        let id = msg.get("id").cloned();
        let is_request = matches!(&id, Some(v) if !v.is_null());
        let Some(method) = msg.get("method").and_then(Value::as_str).map(str::to_owned) else {
            if is_request {
                send(envelope(id.clone().unwrap(), json!({"code": -32600, "message": "missing method"})));
            }
            continue;
        };
        if !is_request {
            continue; // notifications/initialized & friends: acknowledged by silence
        }
        let id = id.unwrap();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let response = match method.as_str() {
            "initialize" => Ok(on_initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools_catalog()),
            "tools/call" => match tools_call(srv, &params) {
                Ok(v) => Ok(v),
                Err(e) => Err(json!({"code": -32603, "message": format!("{e:#}")})),
            },
            other => Err(json!({
                "code": -32601,
                "message": format!("method not found: {other}")
            })),
        };
        match response {
            Ok(result) => send(envelope(id, result)),
            Err(e) => send(envelope(id, e)),
        }
    }
}

fn on_initialize(params: &Value) -> Value {
    // echo whatever version the client asked for, so newer hosts stay happy
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION)
        .to_owned();
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "marginal", "version": env!("CARGO_PKG_VERSION")},
    })
}

// ===========================================================================
// The tool catalog
// ===========================================================================

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema": schema})
}

const BOOK_ARG: &str =
    "a book: its fingerprint, its title (a fragment; ambiguous answers list the candidates), or its numeric id";

fn tools_catalog() -> Value {
    json!({"tools": [
        tool(
            "list_books",
            "Every book in your Marginal library: fingerprint, title, author, format, page count and how many notes each carries. Call this first; the fingerprint it returns is the precise `book` argument for every other tool.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
        tool(
            "book_notes",
            "Everything noted in one book, in reading order: bookmarks; every note (post-it, marginalia, text-anchored or link note) with its page, body and the quoted passage it was born from, if it was born from words; link notes carry their destination; each note carries its connections. Also lists notes from OTHER books pointing into this one.",
            json!({
                "type": "object",
                "properties": {
                    "book": {"type": "string", "description": BOOK_ARG},
                    "page": {"type": "integer", "description": "optional: only this page's notes and bookmarks"}
                },
                "required": ["book"],
                "additionalProperties": false
            }),
        ),
        tool(
            "search_notes",
            "Find notes by a substring across the whole library, or within one book: searches note bodies AND the passages they quote. Case-insensitive for ASCII. Most recently edited first, capped at 100 hits.",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "the substring to look for"},
                    "book": {"type": "string", "description": BOOK_ARG},
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        ),
        tool(
            "page_text",
            "One page's words as plain lines in reading order. Empty text means a scan without a text layer. Capped at 20,000 characters.",
            json!({
                "type": "object",
                "properties": {
                    "book": {"type": "string", "description": BOOK_ARG},
                    "page": {"type": "integer", "description": "1-based; must exist"}
                },
                "required": ["book", "page"],
                "additionalProperties": false
            }),
        ),
        tool(
            "page_range",
            "Several consecutive pages' words at once, each under a '── p. N ──' header, first page included, last page inclusive. At most 100 pages and 40,000 characters; the answer says if it truncated.",
            json!({
                "type": "object",
                "properties": {
                    "book": {"type": "string", "description": BOOK_ARG},
                    "from": {"type": "integer", "description": "first page, 1-based"},
                    "to": {"type": "integer", "description": "last page, inclusive"},
                },
                "required": ["book", "from", "to"],
                "additionalProperties": false
            }),
        ),
        tool(
            "search_text",
            "Find passages in one book's words: every text line containing the query (case-insensitive for ASCII), each with two lines of context before and after. Reads the book page by page; 50-hit cap unless asked otherwise.",
            json!({
                "type": "object",
                "properties": {
                    "book": {"type": "string", "description": BOOK_ARG},
                    "query": {"type": "string", "description": "the substring to look for"},
                    "max_hits": {"type": "integer", "description": "cap, default 50, max 200"}
                },
                "required": ["book", "query"],
                "additionalProperties": false
            }),
        ),
    ]})
}

fn tools_call(srv: &Srv, params: &Value) -> Result<Value> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let empty = Map::new();
    let args = params
        .get("arguments")
        .and_then(Value::as_object)
        .unwrap_or(&empty);

    // A tool that misbehaves answers as isError inside a healthy envelope;
    // only a broken SERVER ever needs the JSON-RPC error channel.
    let result = match name {
        "list_books" => srv.t_list_books(),
        "book_notes" => srv.t_book_notes(args),
        "search_notes" => srv.t_search_notes(args),
        "page_text" => srv.t_page_text(args),
        "page_range" => srv.t_page_range(args),
        "search_text" => srv.t_search_text(args),
        other => bail!("no such tool: {other}"),
    };
    match result {
        Ok(v) => Ok(json!({
            "content": [{"type": "text", "text": serde_json::to_string_pretty(&v)?}],
        })),
        Err(e) => Ok(json!({
            "content": [{"type": "text", "text": format!("{e:#}")}],
            "isError": true,
        })),
    }
}

// ===========================================================================
// Shared argument helpers
// ===========================================================================

fn str_arg(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn int_arg(args: &Map<String, Value>, key: &str) -> Option<i64> {
    args.get(key).and_then(Value::as_i64)
}

fn annotation_id_of(target: &model::LinkTarget) -> Option<&str> {
    match target {
        model::LinkTarget::Annotation(id) => Some(id),
        _ => None,
    }
}

fn open_book_pdf(b: &model::BookMeta) -> Result<pdf::OpenDoc> {
    pdf::OpenDoc::open(std::path::Path::new(&b.path))
        .with_context(|| format!("opening {}", b.title))
}

impl Srv {
    /// The `book` argument: fingerprint → numeric id → title fragment.
    fn resolve_book(&self, args: &Map<String, Value>) -> Result<model::BookMeta> {
        let given = str_arg(args, "book").unwrap_or_default();
        let given = given.trim();
        if given.is_empty() {
            bail!("which book? pass `book`: a fingerprint, a title fragment, or a numeric id (see list_books)");
        }
        let books = self.store.books().context("reading the library")?;
        if let Some(b) = books.iter().find(|b| b.fingerprint == given) {
            return Ok(b.clone());
        }
        if let Ok(id) = given.parse::<i64>() {
            if let Some(b) = books.iter().find(|b| b.id == id) {
                return Ok(b.clone());
            }
        }
        let frag = given.to_lowercase();
        let hits: Vec<&model::BookMeta> = books
            .iter()
            .filter(|b| b.title.to_lowercase().contains(&frag) || b.fingerprint.starts_with(given))
            .collect();
        match hits.len() {
            1 => Ok(hits[0].clone()),
            0 => bail!("no book matches {given:?} — call list_books for the candidates"),
            _ => {
                let list = hits
                    .iter()
                    .take(8)
                    .map(|b| {
                        format!(
                            "  {} · {}",
                            &b.fingerprint[..8.min(b.fingerprint.len())],
                            b.title
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                bail!("{given:?} matches {} books — pick one by fingerprint:\n{list}", hits.len())
            }
        }
    }

    /// The quoted passage a note was born from, when it has one.
    fn quote_of(anchor: &model::Anchor) -> Option<String> {
        let q = match anchor {
            model::Anchor::TextPin { span, .. }
            | model::Anchor::TextMargin { span }
            | model::Anchor::ExtTextPin { span, .. } => span.quote.clone(),
            _ => String::new(),
        };
        (!q.trim().is_empty()).then_some(q)
    }

    /// A link target in two forms: `raw` (what is stored) and `place`
    /// (the resolved location — book, page or URL — when one exists).
    fn target_json(
        target: &model::LinkTarget,
        homes: &HashMap<String, (String, String, u32)>,
        titles: &HashMap<String, String>,
    ) -> Value {
        let raw = serde_json::to_value(target).unwrap_or(Value::Null);
        let mut v = json!({"raw": raw});
        match target {
            model::LinkTarget::Annotation(id) => {
                if let Some((fp, title, page)) = homes.get(id) {
                    v["place"] = json!({"note": id, "book": title, "fingerprint": fp, "page": page});
                }
            }
            model::LinkTarget::Page { book, page } => {
                v["place"] = json!({
                    "book": titles.get(book).cloned().unwrap_or_else(|| "unknown book".into()),
                    "fingerprint": book,
                    "page": page,
                });
            }
            model::LinkTarget::Url(u) => {
                v["place"] = json!({"url": u});
            }
            model::LinkTarget::Image { url } => {
                v["place"] = json!({"image": url});
            }
            model::LinkTarget::WebPage { url } => {
                v["place"] = json!({"web page": url});
            }
        }
        v
    }
}

// ===========================================================================
// The six tools
// ===========================================================================

impl Srv {
    fn t_list_books(&self) -> Result<Value> {
        let counts: HashMap<i64, i64> = self.store.notes_per_book()?.into_iter().collect();
        let books: Vec<Value> = self
            .store
            .books()?
            .into_iter()
            .map(|b| {
                json!({
                    "fingerprint": b.fingerprint,
                    "title": b.title,
                    "author": b.author,
                    "format": b.format.label(),
                    "pages": b.page_count,
                    "notes": counts.get(&b.id).copied().unwrap_or(0),
                    "file": b.path,
                })
            })
            .collect();
        Ok(json!({"count": books.len(), "books": books}))
    }

    fn t_book_notes(&self, args: &Map<String, Value>) -> Result<Value> {
        let b = self.resolve_book(args)?;
        let page: Option<u32> = int_arg(args, "page").map(|p| p.max(1) as u32);
        let titles: HashMap<String, String> = self
            .store
            .books()?
            .into_iter()
            .map(|x| (x.fingerprint.clone(), x.title.clone()))
            .collect();

        let anns: Vec<model::Annotation> = self
            .store
            .annotations_for_book(b.id)?
            .into_iter()
            .filter(|a| page.map_or(true, |p| a.page == p))
            .collect();

        // connections ride beneath their source note, exactly as in the strip
        let raw_links = self.store.links_of_book(b.id)?;
        let ids: Vec<String> = raw_links
            .iter()
            .filter_map(|(_, _, t)| annotation_id_of(t).map(str::to_owned))
            .collect();
        let homes = self.store.annotations_homes(&ids)?;
        let mut links_by_src: HashMap<&str, Vec<Value>> = HashMap::new();
        for (src, link_id, target) in &raw_links {
            links_by_src.entry(src.as_str()).or_default().push(json!({
                "id": link_id,
                "to": Self::target_json(target, &homes, &titles),
            }));
        }

        let notes: Vec<Value> = anns
            .iter()
            .map(|a| {
                let mut n = json!({
                    "id": a.id,
                    "page": a.page,
                    "kind": a.anchor.kind(),
                    "color": a.color,
                    "body": a.body,
                });
                if let Some(q) = Self::quote_of(&a.anchor) {
                    n["quote"] = json!(q);
                }
                if let Some(t) = a.anchor.ext_target() {
                    n["points_at"] = Self::target_json(t, &homes, &titles);
                }
                if let Some(rows) = links_by_src.get(a.id.as_str()) {
                    n["links"] = json!(rows);
                }
                n
            })
            .collect();

        let mut bookmarks: Vec<Value> = self
            .store
            .flags_for_book(b.id)?
            .into_iter()
            .filter(|f| page.map_or(true, |p| f.page == p))
            .map(|f| json!({"page": f.page, "label": f.label, "color": f.color}))
            .collect();
        bookmarks.sort_by_key(|v| v["page"].as_u64().unwrap_or(0));

        let pointed_here: Vec<Value> = self
            .store
            .incoming_ext_links(&b.fingerprint)?
            .into_iter()
            .map(|c| {
                json!({
                    "note": c.src_note_id,
                    "book": c.src_book_title,
                    "fingerprint": c.src_book_fp,
                    "from_page": c.from_page,
                    "points_at_page": c.to_page,
                    "quote": (!c.quote.trim().is_empty()).then_some(c.quote),
                })
            })
            .collect();

        Ok(json!({
            "book": {"title": b.title, "author": b.author, "fingerprint": b.fingerprint, "format": b.format.label(), "pages": b.page_count},
            "bookmarks": bookmarks,
            "notes": notes,
            "pointed_here": pointed_here,
        }))
    }

    fn t_search_notes(&self, args: &Map<String, Value>) -> Result<Value> {
        let q = str_arg(args, "query").unwrap_or_default();
        if q.trim().is_empty() {
            bail!("an empty query finds everything — give me some words");
        }
        let fp_filter = if args.contains_key("book") {
            Some(self.resolve_book(args)?.fingerprint)
        } else {
            None
        };
        let rows: Vec<Value> = self
            .store
            .search_annotations(&q, NOTES_SEARCH_CAP)?
            .into_iter()
            .filter(|(_, fp, _)| fp_filter.as_ref().map_or(true, |want| fp == want))
            .map(|(a, fp, title)| {
                let mut n = json!({
                    "id": a.id,
                    "book": title,
                    "fingerprint": fp,
                    "page": a.page,
                    "kind": a.anchor.kind(),
                    "body": a.body,
                });
                if let Some(quote) = Self::quote_of(&a.anchor) {
                    n["quote"] = json!(quote);
                }
                n
            })
            .collect();
        Ok(json!({"query": q, "hits": rows.len(), "notes": rows}))
    }

    /// One page's words, joined line by line, capped.
    fn page_text_of(&self, b: &model::BookMeta, page: u32) -> Result<(String, usize)> {
        let doc = open_book_pdf(&b)?;
        let total = doc.page_count();
        if page > total {
            bail!("page {page} is beyond the end: {} has {total} pages", b.title);
        }
        let pairs = doc
            .line_texts(page - 1)
            .with_context(|| format!("reading page {page} of {}", b.title))?;
        let joined = pairs.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n");
        let truncated = joined.chars().count() > PAGE_TEXT_CAP;
        let text = if truncated {
            format!("{}\n…[truncated]", joined.chars().take(PAGE_TEXT_CAP).collect::<String>())
        } else {
            joined
        };
        Ok((text, pairs.len()))
    }

    fn t_page_text(&self, args: &Map<String, Value>) -> Result<Value> {
        let b = self.resolve_book(args)?;
        let page = int_arg(args, "page").unwrap_or(1).max(1) as u32;
        let (text, lines) = self.page_text_of(&b, page)?;
        Ok(json!({
            "book": {"title": b.title, "fingerprint": b.fingerprint},
            "page": page,
            "pages": b.page_count,
            "lines": lines,
            "text_layer": lines > 0,
            "text": text,
        }))
    }

    fn t_page_range(&self, args: &Map<String, Value>) -> Result<Value> {
        let b = self.resolve_book(args)?;
        let from = int_arg(args, "from").unwrap_or(1).max(1) as u32;
        let to = int_arg(args, "to").unwrap_or(from as i64).max(from as i64) as u32;
        let doc = open_book_pdf(&b)?;
        let total = doc.page_count();
        let to = to.min(total);
        let mut buf = String::new();
        let mut included: Vec<u32> = Vec::new();
        let mut chars = 0usize;
        let mut truncated = false;
        for p in from..=to {
            let pairs = doc
                .line_texts(p - 1)
                .with_context(|| format!("reading page {p} of {}", b.title))?;
            let body = if pairs.is_empty() {
                "(no text layer on this page)".to_string()
            } else {
                pairs.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n")
            };
            let t = format!("── p. {p} ──\n{body}\n\n");
            let len = t.chars().count();
            if chars + len > RANGE_CAP {
                truncated = true;
                break;
            }
            chars += len;
            included.push(p);
            buf.push_str(&t);
            if p - from + 1 >= RANGE_MAX_PAGES as u32 {
                truncated = p < to;
                break;
            }
        }
        if buf.trim().is_empty() {
            bail!("nothing to read in pages {from}..={to} — is the page range inside {}?", b.title);
        }
        Ok(json!({
            "book": {"title": b.title, "fingerprint": b.fingerprint},
            "from": from,
            "to": to,
            "pages_included": included,
            "text": buf,
            "truncated": truncated,
        }))
    }

    fn t_search_text(&self, args: &Map<String, Value>) -> Result<Value> {
        let b = self.resolve_book(args)?;
        let q = str_arg(args, "query").unwrap_or_default();
        let q = q.trim().to_owned();
        if q.is_empty() {
            bail!("an empty query matches every line — give me some words");
        }
        let q_low = q.to_lowercase();
        let max = int_arg(args, "max_hits")
            .map_or(TEXT_SEARCH_HITS as i64, |m| m.clamp(1, 200)) as usize;
        let doc = open_book_pdf(&b)?;
        let total = doc.page_count();
        let mut hits: Vec<Value> = Vec::new();
        let mut pages_scanned = 1u32;
        'scan: for p in 1..=total {
            pages_scanned = p;
            let pairs = match doc.line_texts(p - 1) {
                Ok(v) => v,
                Err(_) => continue, // a page that yields no text: skip, keep scanning
            };
            if pairs.is_empty() {
                continue;
            }
            let lines: Vec<&str> = pairs.iter().map(|(t, _)| t.as_str()).collect();
            for (i, line) in lines.iter().enumerate() {
                if line.to_lowercase().contains(&q_low) {
                    let start = i.saturating_sub(2);
                    let end = (i + 3).min(lines.len());
                    let context = lines[start..end].join("\n");
                    hits.push(json!({
                        "page": p,
                        "line": i + 1,
                        "match": line,
                        "context": context,
                    }));
                    if hits.len() >= max {
                        break 'scan;
                    }
                }
            }
        }
        Ok(json!({
            "book": {"title": b.title, "fingerprint": b.fingerprint},
            "query": q,
            "hits": hits,
            "pages_scanned": pages_scanned,
            "pages_total": total,
            "more_unseen": hits.len() >= max,
        }))
    }
}

fn main() {
    let mut argv = std::env::args().skip(1);
    let mut db: Option<PathBuf> = None;
    while let Some(a) = argv.next() {
        match a.as_str() {
            "--db" => match argv.next() {
                Some(p) => db = Some(PathBuf::from(p)),
                None => {
                    eprintln!("--db needs a path\nusage: marginal-mcp [--db path/to/marginal.db]");
                    std::process::exit(2);
                }
            },
            other => {
                eprintln!("unknown argument {other:?}\nusage: marginal-mcp [--db path/to/marginal.db]");
                std::process::exit(2);
            }
        }
    }
    let store = match db {
        Some(p) => store::Store::open_read_only(&p),
        None => store::Store::open_read_only_default(),
    };
    let srv = match store {
        Ok(s) => Srv { store: s },
        Err(e) => {
            eprintln!("[marginal-mcp] {e:#}");
            std::process::exit(1);
        }
    };
    serve(&srv);
}
