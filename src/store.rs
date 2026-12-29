//! SQLite persistence (rusqlite). One library database + per-book sidecar files
//! for portability (see sidecar.rs).

use crate::model::*;
use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A link note elsewhere in the library that points into a page of this
/// book — the raw material of the clone painted on the destination page.
/// Derived, never stored twice: when the source note dies, so does this.
#[derive(Clone, Debug)]
pub struct IncomingExt {
    pub src_note_id: String,
    pub src_book_fp: String,
    pub src_book_title: String,
    /// the page the source note lives on — what the clone shows and
    /// returns to
    pub from_page: u32,
    /// the page here that receives the pointer
    pub to_page: u32,
    /// the excerpt, when the link was born from selected words
    pub quote: String,
}

/// The cached bytes of a web image (an `Image` note's picture): what one
/// URL once fetched, with its format label (`png`/`jpeg`/…) and the time it
/// was fetched. One row per URL — the URL is where it came from, the hash
/// is how it is looked up.
#[derive(Clone, Debug, PartialEq)]
pub struct WebImage {
    pub bytes: Vec<u8>,
    pub kind: String,
    pub fetched_at: i64,
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;",
        )?;
        let store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_default() -> Result<Store> {
        let new_db = data_dir().join("marginal.db");
        if !new_db.exists() {
            let legacy = legacy_data_dir();
            for name in ["glossa.db", "glossa.db-wal", "glossa.db-shm"] {
                let src = legacy.join(name);
                if src.exists() {
                    if let Some(parent) = new_db.parent() {
                        let _ = std::fs::create_dir_all(parent);
                        let _ = std::fs::copy(&src, parent.join(name.replace("glossa", "marginal")));
                    }
                }
            }
        }
        Store::open(&new_db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS books (
                id           INTEGER PRIMARY KEY,
                fingerprint  TEXT NOT NULL UNIQUE,
                path         TEXT NOT NULL UNIQUE,
                title        TEXT NOT NULL,
                author       TEXT,
                format       TEXT NOT NULL,
                page_count   INTEGER,
                size_bytes   INTEGER NOT NULL DEFAULT 0,
                mtime        INTEGER NOT NULL DEFAULT 0,
                thumb        BLOB,
                added_at     INTEGER NOT NULL DEFAULT 0,
                last_opened  INTEGER NOT NULL DEFAULT 0,
                last_page    INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS annotations (
                id         TEXT PRIMARY KEY,
                book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                page       INTEGER NOT NULL,
                kind       TEXT NOT NULL,
                anchor     TEXT NOT NULL,
                body       TEXT NOT NULL DEFAULT '',
                color      TEXT NOT NULL DEFAULT 'yellow',
                created_at INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_ann_book ON annotations(book_id, page);

            CREATE TABLE IF NOT EXISTS links (
                id      TEXT PRIMARY KEY,
                src_id  TEXT NOT NULL REFERENCES annotations(id) ON DELETE CASCADE,
                target  TEXT NOT NULL,
                created_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_links_src ON links(src_id);

            -- where a clone of a link note sits on the destination page it
            -- appears on: (the source note, the destination book's stable
            -- fingerprint, the destination page) → the dragged card slot
            CREATE TABLE IF NOT EXISTS ext_slots (
                src_note_id TEXT NOT NULL,
                book_fp     TEXT NOT NULL,
                page        INTEGER NOT NULL,
                x           REAL NOT NULL,
                y           REAL NOT NULL,
                PRIMARY KEY (src_note_id, book_fp, page)
            );

            -- the cached bytes of a web-image note's picture: what one URL
            -- once fetched, keyed by its sha256, so the desk re-renders
            -- offline and dead links stay immortal
            CREATE TABLE IF NOT EXISTS web_images (
                url_hash   TEXT PRIMARY KEY,
                url        TEXT NOT NULL,
                bytes      BLOB NOT NULL,
                kind       TEXT NOT NULL DEFAULT '',
                fetched_at INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS flags (
                id         TEXT PRIMARY KEY,
                book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                page       INTEGER NOT NULL,
                x          REAL NOT NULL DEFAULT 0.5,
                color      TEXT NOT NULL DEFAULT 'red',
                label      TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_flags_book ON flags(book_id, page);",
        )?;

        // a books table from an earlier Marginal lacks the last-page memory
        let had_last_page: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('books') WHERE name='last_page'",
            [],
            |r| r.get(0),
        )?;
        if had_last_page == 0 {
            self.conn.execute(
                "ALTER TABLE books ADD COLUMN last_page INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        Ok(())
    }

    // -- meta ---------------------------------------------------------------

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?)
    }

    // -- books --------------------------------------------------------------

    fn row_to_book(r: &Row) -> rusqlite::Result<BookMeta> {
        let fmt: String = r.get("format")?;
        let format = match fmt.to_ascii_lowercase().as_str() {
            "pdf" => BookFormat::Pdf,
            "epub" => BookFormat::Epub,
            "mobi" => BookFormat::Mobi,
            "azw3" => BookFormat::Azw3,
            "fb2" => BookFormat::Fb2,
            "djvu" => BookFormat::Djvu,
            "cbz" => BookFormat::Cbz,
            _ => BookFormat::Other,
        };
        Ok(BookMeta {
            id: r.get("id")?,
            fingerprint: r.get("fingerprint")?,
            path: r.get("path")?,
            title: r.get("title")?,
            author: r.get("author")?,
            format,
            page_count: r.get("page_count")?,
            size_bytes: r.get("size_bytes")?,
            mtime: r.get("mtime")?,
            has_thumb: r.get::<_, Option<Vec<u8>>>("thumb")?.is_some(),
        })
    }

    pub fn book_by_id(&self, id: i64) -> Result<BookMeta> {
        Ok(self.conn.query_row(
            "SELECT * FROM books WHERE id=?1",
            params![id],
            Self::row_to_book,
        )?)
    }

    pub fn book_by_fingerprint(&self, fp: &str) -> Result<Option<BookMeta>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM books WHERE fingerprint=?1",
                params![fp],
                Self::row_to_book,
            )
            .optional()?)
    }

    pub fn books(&self) -> Result<Vec<BookMeta>> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM books ORDER BY title COLLATE NOCASE")?;
        let rows = stmt.query_map([], Self::row_to_book)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The books opened most recently, freshest first — the library's
    /// "what you've been living in" shelf. `last_opened == 0` (never
    /// opened) stays out.
    pub fn recent_books(&self, limit: i64) -> Result<Vec<BookMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM books WHERE last_opened > 0 ORDER BY last_opened DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], Self::row_to_book)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Returns true when the database already has this path with identical
    /// size + mtime (cheap re-scan fast-path; no hashing needed).
    pub fn book_unchanged(&self, path: &str, size: i64, mtime: i64) -> Result<bool> {
        let found: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT size_bytes, mtime FROM books WHERE path=?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(matches!(found, Some((s, m)) if s == size && m == mtime))
    }

    /// Insert or correct book facts. `fingerprint` is source of truth.
    pub fn upsert_book(
        &self,
        fingerprint: &str,
        path: &str,
        title: &str,
        format: BookFormat,
        size: i64,
        mtime: i64,
    ) -> Result<i64> {
        let now = now_secs();
        // Existing row, same fingerprint (book moved or re-added)?
        let by_fp: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM books WHERE fingerprint=?1",
                params![fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = by_fp {
            self.conn.execute(
                "UPDATE books SET path=?2, size_bytes=?3, mtime=?4 WHERE id=?1",
                params![id, path, size, mtime],
            )?;
            return Ok(id);
        }
        // Existing row at same path but different content (file replaced)?
        let by_path: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM books WHERE path=?1",
                params![path],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = by_path {
            self.conn.execute(
                "UPDATE books SET fingerprint=?2, size_bytes=?3, mtime=?4,
                                   page_count=NULL, thumb=NULL WHERE id=?1",
                params![id, fingerprint, size, mtime],
            )?;
            return Ok(id);
        }
        // New book.
        self.conn.execute(
            "INSERT INTO books(fingerprint, path, title, author, format, size_bytes, mtime, added_at)
             VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7)",
            params![fingerprint, path, title, format.label(), size, mtime, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn set_thumb(&self, id: i64, png: &[u8]) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET thumb=?2 WHERE id=?1",
            params![id, png],
        )?;
        Ok(())
    }

    pub fn set_page_count(&self, id: i64, n: u32) -> Result<()> {
        self.conn
            .execute("UPDATE books SET page_count=?2 WHERE id=?1", params![id, n as i64])?;
        Ok(())
    }

    pub fn thumb(&self, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT thumb FROM books WHERE id=?1", params![id], |r| {
                r.get(0)
            })
            .optional()?
            .flatten())
    }

    pub fn touch_opened(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET last_opened=?2 WHERE id=?1",
            params![id, now_secs()],
        )?;
        Ok(())
    }

    /// Remember where the reader left off — reopening resumes there.
    pub fn set_last_page(&self, id: i64, page: u32) -> Result<()> {
        self.conn
            .execute("UPDATE books SET last_page=?2 WHERE id=?1", params![id, page as i64])?;
        Ok(())
    }

    pub fn last_page(&self, id: i64) -> Result<Option<u32>> {
        let p: Option<i64> = self
            .conn
            .query_row("SELECT last_page FROM books WHERE id=?1", params![id], |r| {
                r.get(0)
            })
            .optional()
            .unwrap_or(None);
        Ok(p.map(|v| v.max(1) as u32))
    }

    // -- annotations ---------------------------------------------------------

    fn row_to_annotation(r: &Row) -> rusqlite::Result<Annotation> {
        let anchor_raw: String = r.get("anchor")?;
        let anchor = serde_json::from_str(&anchor_raw)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e)))?;
        Ok(Annotation {
            id: r.get("id")?,
            page: r.get::<_, i64>("page")? as u32,
            anchor,
            body: r.get("body")?,
            color: r.get("color")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
        })
    }

    pub fn annotations_for_book(&self, book_id: i64) -> Result<Vec<Annotation>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM annotations WHERE book_id=?1 ORDER BY page, created_at",
        )?;
        let rows = stmt.query_map(params![book_id], Self::row_to_annotation)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn insert_annotation(&self, book_id: i64, ann: &Annotation) -> Result<()> {
        self.conn.execute(
            "INSERT INTO annotations(id, book_id, page, kind, anchor, body, color, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                ann.id,
                book_id,
                ann.page as i64,
                annotation_kind(&ann.anchor),
                serde_json::to_string(&ann.anchor)?,
                ann.body,
                ann.color,
                ann.created_at,
                ann.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn update_annotation(&self, id: &str, body: &str, color: &str, page: u32, anchor: &Anchor, updated_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE annotations SET body=?2, color=?3, page=?4, anchor=?5, updated_at=?6 WHERE id=?1",
            params![id, body, color, page as i64, serde_json::to_string(anchor)?, updated_at],
        )?;
        Ok(())
    }

    pub fn delete_annotation(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM annotations WHERE id=?1", params![id])?;
        // the clone slots of a deleted link note would only point at ghosts
        self.conn
            .execute("DELETE FROM ext_slots WHERE src_note_id=?1", params![id])?;
        Ok(())
    }

    // -- external-page links --------------------------------------------------

    /// One link note (anywhere in the library) that points INTO the book
    /// with this fingerprint. These drive the clones painted on the
    /// destination pages — derived, never stored twice.
    pub fn incoming_ext_links(&self, fingerprint: &str) -> Result<Vec<IncomingExt>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.page, a.anchor, b.fingerprint, COALESCE(b.title, '')
             FROM annotations a JOIN books b ON b.id = a.book_id
             WHERE a.kind IN ('extpostit', 'exttextpin')",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (src_note_id, from_page_i, anchor_raw, src_book_fp, src_book_title) = row?;
            let from_page = from_page_i.max(0) as u32;
            let Ok(anchor) = serde_json::from_str::<crate::model::Anchor>(&anchor_raw) else {
                continue;
            };
            let Some(crate::model::LinkTarget::Page { book: fp, page: to_page }) =
                anchor.ext_target()
            else {
                continue;
            };
            if fp != fingerprint || *to_page == from_page {
                continue; // pointing elsewhere, or at its own page
            }
            let quote = match &anchor {
                crate::model::Anchor::ExtTextPin { span, .. } => span.quote.clone(),
                _ => String::new(),
            };
            out.push(IncomingExt {
                src_note_id,
                src_book_fp,
                src_book_title,
                from_page,
                to_page: *to_page,
                quote,
            });
        }
        Ok(out)
    }

    /// Where a clone was dragged on a destination page (missing = first
    /// visit: it stacks in a corner).
    pub fn ext_slot(&self, src_note_id: &str, book_fp: &str, page: u32) -> Result<Option<[f32; 2]>> {
        Ok(self
            .conn
            .query_row(
                "SELECT x, y FROM ext_slots WHERE src_note_id=?1 AND book_fp=?2 AND page=?3",
                params![src_note_id, book_fp, page],
                |r| Ok([r.get::<_, f64>(0)? as f32, r.get::<_, f64>(1)? as f32]),
            )
            .optional()?)
    }

    /// Remember a clone's dragged position on a destination page.
    pub fn set_ext_slot(
        &self,
        src_note_id: &str,
        book_fp: &str,
        page: u32,
        x: f32,
        y: f32,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ext_slots (src_note_id, book_fp, page, x, y)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (src_note_id, book_fp, page)
             DO UPDATE SET x=excluded.x, y=excluded.y",
            params![src_note_id, book_fp, page, x as f64, y as f64],
        )?;
        Ok(())
    }

    // -- web images -------------------------------------------------------------

    pub fn cached_web_image(&self, url_hash: &str) -> Result<Option<WebImage>> {
        Ok(self
            .conn
            .query_row(
                "SELECT bytes, kind, fetched_at FROM web_images WHERE url_hash=?1",
                params![url_hash],
                |r| {
                    Ok(WebImage {
                        bytes: r.get(0)?,
                        kind: r.get(1)?,
                        fetched_at: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_web_image(
        &self,
        url: &str,
        url_hash: &str,
        bytes: &[u8],
        kind: &str,
        fetched_at: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO web_images (url_hash, url, bytes, kind, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (url_hash) DO UPDATE
                SET bytes=excluded.bytes, kind=excluded.kind, fetched_at=excluded.fetched_at",
            params![url_hash, url, bytes, kind, fetched_at],
        )?;
        Ok(())
    }

    // -- bookmark tabs ---------------------------------------------------------

    pub fn flags_for_book(&self, book_id: i64) -> Result<Vec<crate::model::Flag>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, page, x, color, label, created_at, updated_at
             FROM flags WHERE book_id=?1 ORDER BY page, created_at",
        )?;
        let rows = stmt.query_map(params![book_id], |r| {
            Ok(crate::model::Flag {
                id: r.get(0)?,
                page: r.get::<_, i64>(1)? as u32,
                x: r.get(2)?,
                color: r.get(3)?,
                label: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn insert_flag(&self, book_id: i64, f: &crate::model::Flag) -> Result<()> {
        self.conn.execute(
            "INSERT INTO flags(id, book_id, page, x, color, label, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![f.id, book_id, f.page as i64, f.x, f.color, f.label, f.created_at, f.updated_at],
        )?;
        Ok(())
    }

    pub fn update_flag(&self, id: &str, page: u32, x: f32, color: &str, label: &str, updated_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE flags SET page=?2, x=?3, color=?4, label=?5, updated_at=?6 WHERE id=?1",
            params![id, page as i64, x, color, label, updated_at],
        )?;
        Ok(())
    }

    pub fn delete_flag(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM flags WHERE id=?1", params![id])?;
        Ok(())
    }

    // -- links ---------------------------------------------------------------

    pub fn links_for(&self, src_id: &str) -> Result<Vec<(String, LinkTarget)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, target FROM links WHERE src_id=?1 ORDER BY created_at")?;
        let rows = stmt.query_map(params![src_id], |r| {
            let id: String = r.get(0)?;
            let raw: String = r.get(1)?;
            let target: LinkTarget =
                serde_json::from_str(&raw).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            Ok((id, target))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn insert_link(&self, src_id: &str, target: &LinkTarget) -> Result<String> {
        // Dedupe: identical (src, target) links.
        let existing = self.links_for(src_id)?;
        if existing.iter().any(|(_, t)| t == target) {
            return Ok(existing
                .iter()
                .find(|(_, t)| t == target)
                .unwrap()
                .0
                .clone());
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO links(id, src_id, target, created_at) VALUES(?1, ?2, ?3, ?4)",
            params![id, src_id, serde_json::to_string(target)?, now_secs()],
        )?;
        Ok(id)
    }

    pub fn delete_link(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM links WHERE id=?1", params![id])?;
        Ok(())
    }

    // -- read-only access (the MCP server, marginal-mcp) ---------------------

    /// A SQL-level read-only store for tools that only read: full file
    /// access, so WAL coexists with a live app; busy-waits politely instead
    /// of failing on lock contention; never runs the migration. An absent
    /// database is an error — reading must not conjure one.
    #[allow(dead_code)] // marginal-mcp's opening
    pub fn open_read_only(path: &Path) -> Result<Store> {
        if !path.exists() {
            anyhow::bail!(
                "no library database at {} — open Marginal once, then retry",
                path.display()
            );
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database at {} (read-only)", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(2000))?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Store { conn })
    }

    #[allow(dead_code)] // marginal-mcp's opening
    pub fn open_read_only_default() -> Result<Store> {
        Self::open_read_only(&data_dir().join("marginal.db"))
    }

    /// Notes by substring across the whole library — the body and the
    /// quoted passage (which lives inside the anchor JSON). Most recently
    /// touched first, capped.
    #[allow(dead_code)] // marginal-mcp's search
    pub fn search_annotations(
        &self,
        q: &str,
        limit: usize,
    ) -> Result<Vec<(Annotation, String, String)>> {
        let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let like = format!("%{esc}%");
        let mut stmt = self.conn.prepare(
            "SELECT a.anchor, a.id, a.page, a.body, a.color, a.created_at, a.updated_at,
                    b.fingerprint, COALESCE(b.title, '')
             FROM annotations a JOIN books b ON b.id = a.book_id
             WHERE a.body LIKE ?1 ESCAPE '\\' OR a.anchor LIKE ?1 ESCAPE '\\'
             ORDER BY a.updated_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like, limit as i64], |r| {
            let anchor: crate::model::Anchor =
                serde_json::from_str(&r.get::<_, String>(0)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            Ok((
                Annotation {
                    id: r.get(1)?,
                    page: r.get::<_, i64>(2)? as u32,
                    anchor,
                    body: r.get(3)?,
                    color: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                },
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// (book_id, note count) for every book that has notes.
    #[allow(dead_code)] // marginal-mcp's counts
    pub fn notes_per_book(&self) -> Result<Vec<(i64, i64)>> {
        let mut stmt =
            self.conn
                .prepare("SELECT book_id, COUNT(*) FROM annotations GROUP BY book_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Where the given annotations live — (id → fingerprint, title, page).
    /// Link targets resolve into real, jumpable places through this.
    #[allow(dead_code)] // marginal-mcp's link resolution
    pub fn annotations_homes(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, String, u32)>> {
        let mut out = std::collections::HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT a.id, b.fingerprint, COALESCE(b.title, ''), a.page
             FROM annotations a JOIN books b ON b.id = a.book_id WHERE a.id = ?1",
        )?;
        for id in ids {
            if out.contains_key(id) {
                continue;
            }
            let home = stmt
                .query_row(params![id], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? as u32,
                    ))
                })
                .optional()?;
            if let Some(h) = home {
                out.insert(id.clone(), h);
            }
        }
        Ok(out)
    }

    /// All links originating from annotations of a book: (annotation_id, link_id, target).
    pub fn links_of_book(&self, book_id: i64) -> Result<Vec<(String, String, LinkTarget)>> {
        let mut stmt = self.conn.prepare(
            "SELECT l.src_id, l.id, l.target FROM links l
             JOIN annotations a ON a.id = l.src_id
             WHERE a.book_id = ?1 ORDER BY l.created_at",
        )?;
        let rows = stmt.query_map(params![book_id], |r| {
            let src: String = r.get(0)?;
            let id: String = r.get(1)?;
            let raw: String = r.get(2)?;
            let target: LinkTarget =
                serde_json::from_str(&raw).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            Ok((src, id, target))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn annotation_kind(a: &Anchor) -> &'static str {
    a.kind()
}

/// Internal helper: book + stored stat, used by scanning.
#[allow(dead_code)]
pub struct BookWithStat {
    #[allow(dead_code)]
    pub book: BookMeta,
}

/// Well-known data directory (XDG) for marginal's database and pdfium binary.
pub fn legacy_data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("glossa")
}

/// Shared handle so background scan/thumb workers can use the store too.
pub type SharedStore = Arc<Mutex<Store>>;

pub fn with_store<T>(store: &SharedStore, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
    let g = store
        .lock()
        .map_err(|_| anyhow!("store mutex poisoned"))?;
    f(&g)
}

/// Well-known data directory (XDG) for marginal's database and pdfium binary.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("marginal")
}

#[cfg(test)]
mod flag_store_tests {
    use super::*;
    use crate::model::Flag;

    fn temp_store() -> Store {
        let dir = std::env::temp_dir().join(format!(
            "marginal-flag-test-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("test.db")).unwrap()
    }

    fn tab(page: u32, x: f32, color: &str, label: &str) -> Flag {
        Flag {
            id: uuid::Uuid::new_v4().to_string(),
            page,
            x,
            color: color.to_owned(),
            label: label.to_owned(),
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn tabs_round_trip_through_the_store() {
        let store = temp_store();
        let book = store
            .upsert_book("fp-flags", "/tmp/x.pdf", "T", BookFormat::Pdf, 1, 1)
            .unwrap();
        let a = tab(2, 0.3, "red", "quotes");
        let b = tab(9, 0.8, "green", "");
        store.insert_flag(book, &a).unwrap();
        store.insert_flag(book, &b).unwrap();

        let all = store.flags_for_book(book).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].label, "quotes"); // ordered by page
        assert_eq!(all[1].page, 9);
        assert_eq!(all[1].color, "green");

        store
            .update_flag(&a.id, 4, 0.75, "pink", "renamed", 7)
            .unwrap();
        let moved = store.flags_for_book(book).unwrap();
        let m = moved.iter().find(|f| f.id == a.id).unwrap();
        assert_eq!((m.page, m.x, m.color.as_str(), m.label.as_str()), (4, 0.75, "pink", "renamed"));

        store.delete_flag(&b.id).unwrap();
        let left = store.flags_for_book(book).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, a.id);
    }
}

#[cfg(test)]
mod last_page_tests {
    use super::*;

    pub(super) fn temp_store() -> (Store, i64) {
        let dir = std::env::temp_dir().join(format!(
            "marginal-page-test-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO books (id, fingerprint, path, title, format, size_bytes, mtime)
                 VALUES (1, 'fp-page-test', '/x', 'T', 'pdf', 0, 0)",
                [],
            )
            .unwrap();
        (store, 1)
    }

    #[test]
    fn the_reader_remembers_its_page() {
        let (store, book) = temp_store();
        // a fresh book starts at the first page
        assert_eq!(store.last_page(book).unwrap(), Some(1));
        // a move persists and reads back
        store.set_last_page(book, 33).unwrap();
        assert_eq!(store.last_page(book).unwrap(), Some(33));
        // nonsensical pages never enter the memory
        store.set_last_page(book, 0).unwrap();
        assert_eq!(store.last_page(book).unwrap(), Some(1));
        // a book the store has never seen: nothing to remember
        assert_eq!(store.last_page(99).unwrap(), None);
    }
}

#[cfg(test)]
mod ext_note_tests {

    /// An external-page note persists end to end: insert with the new
    /// anchor kinds, read back identical (the anchor column is the serde
    /// JSON form), and its kind label is stored for the strip's filters.
    #[test]
    fn ext_notes_round_trip_through_the_store() {
        let (store, book) = super::last_page_tests::temp_store();
        let now = 12_345;
        let target = crate::model::LinkTarget::Page { book: "other-fp".into(), page: 9 };
        let span = crate::model::TextSpan {
            start: 3,
            end: 30,
            lines: vec![[0.2, 0.3, 0.8, 0.36]],
            quote: "the passage that pointed somewhere".into(),
        };
        let anns = [
            crate::model::Annotation {
                id: "ext-1".into(),
                page: 2,
                anchor: crate::model::Anchor::ExtPostIt {
                    target: target.clone(),
                    x: 0.4,
                    y: 0.5,
                    card: None,
                    card_s: None,
                    size: None,
                },
                body: "see the map".into(),
                color: "yellow".into(),
                created_at: now,
                updated_at: now,
            },
            crate::model::Annotation {
                id: "ext-2".into(),
                page: 2,
                anchor: crate::model::Anchor::ExtTextPin {
                    target,
                    span,
                    card: None,
                    card_s: None,
                    size: None,
                },
                body: String::new(),
                color: "yellow".into(),
                created_at: now,
                updated_at: now,
            },
        ];
        for a in &anns {
            store.insert_annotation(book, a).unwrap();
        }
        let back = store.annotations_for_book(book).unwrap();
        for a in &anns {
            let found = back.iter().find(|b| b.id == a.id).expect("ext note survived");
            assert_eq!(found.anchor, a.anchor);
            assert_eq!(found.body, a.body);
        }
    }
}

#[cfg(test)]
mod clone_tests {
    use super::*;

    fn two_books() -> Store {
        let dir = std::env::temp_dir().join(format!(
            "marginal-clone-test-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO books (id, fingerprint, path, title, format, size_bytes, mtime)
                 VALUES (1, 'fp-a', '/a', 'Book A', 'pdf', 0, 0)",
                [],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO books (id, fingerprint, path, title, format, size_bytes, mtime)
                 VALUES (2, 'fp-b', '/b', 'Book B', 'pdf', 0, 0)",
                [],
            )
            .unwrap();
        store
    }

    fn insert_ext(store: &Store, id: &str, book_id: i64, page: u32, target: crate::model::LinkTarget) {
        let anchor = crate::model::Anchor::ExtPostIt {
            target,
            x: 0.5,
            y: 0.5,
            card: None,
            card_s: None,
            size: None,
        };
        let t = serde_json::to_string(&anchor).unwrap();
        let kind = anchor.kind();
        store
            .conn
            .execute(
                "INSERT INTO annotations (id, book_id, page, kind, anchor, body, color, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', 'blue', 0, 0)",
                params![id, book_id, page as i64, kind, t],
            )
            .unwrap();
    }

    #[test]
    fn incoming_ext_links_find_the_destination_book() {
        let store = two_books();
        // a note on book A pointing at page 9 of book B
        insert_ext(
            &store,
            "n1",
            1,
            3,
            crate::model::LinkTarget::Page { book: "fp-b".into(), page: 9 },
        );
        // a self-pointer inside book A (page 3 → page 3) must not count
        insert_ext(
            &store,
            "n2",
            1,
            3,
            crate::model::LinkTarget::Page { book: "fp-a".into(), page: 3 },
        );
        // an internal pointer from book A p.2 → book B p.4
        insert_ext(
            &store,
            "n3",
            1,
            2,
            crate::model::LinkTarget::Page { book: "fp-b".into(), page: 4 },
        );

        let incoming_b = store.incoming_ext_links("fp-b").unwrap();
        assert_eq!(incoming_b.len(), 2, "B receives both pointers");
        let n1 = incoming_b.iter().find(|r| r.src_note_id == "n1").unwrap();
        assert_eq!(n1.from_page, 3);
        assert_eq!(n1.to_page, 9);
        assert_eq!(n1.src_book_title, "Book A");
        assert!(incoming_b
            .iter()
            .all(|r| r.src_note_id != "n2"), "self-pointer excluded");

        let incoming_a = store.incoming_ext_links("fp-a").unwrap();
        assert!(incoming_a.is_empty(), "A receives nothing");
        assert!(store.incoming_ext_links("fp-ghost").unwrap().is_empty());
    }

    #[test]
    fn clone_slots_round_trip_per_destination() {
        let store = two_books();
        assert_eq!(store.ext_slot("n1", "fp-b", 9).unwrap(), None);
        store.set_ext_slot("n1", "fp-b", 9, 0.3, 0.4).unwrap();
        assert_eq!(
            store.ext_slot("n1", "fp-b", 9).unwrap(),
            Some([0.3, 0.4])
        );
        // the same note gets independent slots per destination page
        assert_eq!(store.ext_slot("n1", "fp-b", 10).unwrap(), None);
        store.set_ext_slot("n1", "fp-b", 10, 0.1, 0.1).unwrap();
        assert_eq!(store.ext_slot("n1", "fp-b", 9).unwrap(), Some([0.3, 0.4]));
        // and re-dragging overwrites
        store.set_ext_slot("n1", "fp-b", 9, 0.7, 0.2).unwrap();
        assert_eq!(store.ext_slot("n1", "fp-b", 9).unwrap(), Some([0.7, 0.2]));
    }

    #[test]
    fn deleting_a_note_forgets_its_clone_slots() {
        let store = two_books();
        insert_ext(
            &store,
            "n1",
            1,
            3,
            crate::model::LinkTarget::Page { book: "fp-b".into(), page: 9 },
        );
        store.set_ext_slot("n1", "fp-b", 9, 0.5, 0.5).unwrap();
        store.delete_annotation("n1").unwrap();
        assert_eq!(
            store.ext_slot("n1", "fp-b", 9).unwrap(),
            None,
            "a deleted source leaves no ghost slot"
        );
    }
}

#[cfg(test)]
mod web_image_tests {
    use super::*;
    use image::ImageEncoder;

    fn temp_store() -> Store {
        let dir = std::env::temp_dir().join(format!(
            "marginal-webimg-test-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("t.db")).unwrap()
    }

    fn png() -> Vec<u8> {
        let mut png: Vec<u8> = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut png);
        encoder
            .write_image(&[80, 40, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        png
    }

    /// The cache round trips: a miss, a store, a hit with identical bytes,
    /// and a refetch overwriting in place. No url-hash helper here — this
    /// module also compiles into marginal-mcp, which has no webimage; the
    /// hash function itself is tested where it lives.
    #[test]
    fn web_image_bytes_round_trip_through_the_store() {
        let store = temp_store();
        let url = "https://example.com/pic.png";
        let hash = "hash-of-example-com-pic-png";
        assert_eq!(store.cached_web_image(hash).unwrap(), None, "no ghost");

        store
            .set_web_image(url, hash, &png(), "png", 1000)
            .unwrap();
        let hit = store.cached_web_image(hash).unwrap().expect("cached");
        assert_eq!(hit.bytes, png());
        assert_eq!(hit.kind, "png");
        assert_eq!(hit.fetched_at, 1000);

        // a refetch (↻ on the pic) overwrites the row in place
        store.set_web_image(url, hash, &[1, 2, 3], "jpeg", 2000).unwrap();
        let hit = store.cached_web_image(hash).unwrap().expect("recached");
        assert_eq!(hit.bytes, vec![1, 2, 3]);
        assert_eq!(hit.kind, "jpeg");
        assert_eq!(hit.fetched_at, 2000);
    }

    /// An `Image` note persists end to end like its Page sibling: the URL
    /// travels inside the anchor JSON, the kind label stays that of the
    /// external family, and the picture bytes live alone in their cache —
    /// never inside the note.
    #[test]
    fn image_notes_round_trip_through_the_store() {
        let store = temp_store();
        store
            .conn
            .execute(
                "INSERT INTO books (id, fingerprint, path, title, format, size_bytes, mtime)
                 VALUES (1, 'fp-img', '/x', 'T', 'pdf', 0, 0)",
                [],
            )
            .unwrap();
        let anchor = crate::model::Anchor::ExtPostIt {
            target: crate::model::LinkTarget::Image {
                url: "https://example.com/pic.png".into(),
            },
            x: 0.5,
            y: 0.5,
            card: None,
            card_s: None,
            size: None,
        };
        store
            .conn
            .execute(
                "INSERT INTO annotations (id, book_id, page, kind, anchor, body, color, created_at, updated_at)
                 VALUES ('img-1', 1, 1, ?1, ?2, '', 'yellow', 0, 0)",
                params![anchor.kind(), serde_json::to_string(&anchor).unwrap()],
            )
            .unwrap();
        let back = store.annotations_for_book(1).unwrap();
        assert_eq!(back.len(), 1);
        let ann = &back[0];
        assert_eq!(ann.anchor.kind(), "extpostit");
        match &ann.anchor {
            crate::model::Anchor::ExtPostIt { target, .. } => match target {
                crate::model::LinkTarget::Image { url } => {
                    assert_eq!(url, "https://example.com/pic.png");
                }
                _ => panic!("target changed shape"),
            },
            _ => panic!("anchor changed shape"),
        }
    }
}
