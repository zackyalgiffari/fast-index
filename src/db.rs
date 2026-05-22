use std::{
    collections::HashSet,
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

use crate::parse::Symbol;

pub struct Db {
    conn: Mutex<Connection>,
}

pub struct LineMatch {
    pub path: String,
    pub line: u32,
    pub content: String,
}

pub struct SymbolHit {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub start_line: u32,
    pub end_line: u32,
    pub signature: String,
}

pub struct StatsSummary {
    pub current_files: i64,
    pub current_lines: i64,
    pub current_symbols: i64,
    pub current_bytes_raw: i64,
    pub current_bytes_compressed: i64,
    pub files_indexed: i64,
    pub files_skipped: i64,
    pub files_deleted: i64,
    pub lines_indexed: i64,
    pub symbols_indexed: i64,
    pub last_indexed_at: i64,
    pub last_elapsed_ms: i64,
}

pub struct IngestRunRecord {
    pub files_indexed: u64,
    pub files_skipped: u64,
    pub files_deleted: u64,
    pub lines_indexed: u64,
    pub symbols_indexed: u64,
    pub bytes_raw: u64,
    pub bytes_compressed: u64,
    pub elapsed_ms: u64,
}

pub struct FileIndex<'a> {
    pub rel_path: &'a str,
    pub lang: &'a str,
    pub mtime_ns: i64,
    pub content_hash: &'a [u8],
    pub byte_size: i64,
    pub lines: &'a [(u32, String)],
    pub symbols: &'a [Symbol],
}

impl Db {
    pub fn open(root: &Path) -> Result<Self> {
        let lcci_dir = root.join(".lcci");
        std::fs::create_dir_all(&lcci_dir).context("create .lcci dir")?;

        let db_path = lcci_dir.join("index.db");
        let conn = Connection::open(&db_path).context("open index.db")?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous   = NORMAL;",
        )?;

        Self::ensure_schema(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn ensure_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS file_registry (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                path            TEXT    UNIQUE NOT NULL,
                language        TEXT    NOT NULL,
                mtime_ns        INTEGER NOT NULL,
                content_hash    BLOB    NOT NULL,
                last_indexed_at INTEGER NOT NULL,
                byte_size       INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_file_path ON file_registry(path);

            CREATE VIRTUAL TABLE IF NOT EXISTS line_index USING fts5(
                file_id     UNINDEXED,
                line_number UNINDEXED,
                content,
                tokenize = "unicode61 remove_diacritics 2 tokenchars '_-'"
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS symbol_index USING fts5(
                file_id         UNINDEXED,
                symbol_name,
                symbol_kind     UNINDEXED,
                start_line      UNINDEXED,
                end_line        UNINDEXED,
                signature,
                body_compressed,
                tokenize = "unicode61 remove_diacritics 2 tokenchars '_-'"
            );

            CREATE TABLE IF NOT EXISTS index_stats (
                id                INTEGER PRIMARY KEY CHECK (id = 1),
                files_indexed     INTEGER NOT NULL DEFAULT 0,
                files_skipped     INTEGER NOT NULL DEFAULT 0,
                files_deleted     INTEGER NOT NULL DEFAULT 0,
                lines_indexed     INTEGER NOT NULL DEFAULT 0,
                symbols_indexed   INTEGER NOT NULL DEFAULT 0,
                bytes_raw         INTEGER NOT NULL DEFAULT 0,
                bytes_compressed  INTEGER NOT NULL DEFAULT 0,
                last_indexed_at   INTEGER NOT NULL DEFAULT 0,
                last_elapsed_ms   INTEGER NOT NULL DEFAULT 0
            );
            "#,
        )?;
        Ok(())
    }

    pub fn validate_schema(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        for table in ["file_registry", "line_index", "symbol_index", "index_stats"] {
            let exists: i64 = conn.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = ?1",
                params![table],
                |row| row.get(0),
            )?;
            if exists == 0 {
                bail!("missing required table: {table}");
            }
        }

        Ok(())
    }

    pub fn record_ingest_run(&self, record: IngestRunRecord) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        conn.execute(
            "INSERT INTO index_stats
                 (id, files_indexed, files_skipped, files_deleted, lines_indexed,
                  symbols_indexed, bytes_raw, bytes_compressed, last_indexed_at, last_elapsed_ms)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 files_indexed = files_indexed + excluded.files_indexed,
                 files_skipped = files_skipped + excluded.files_skipped,
                 files_deleted = files_deleted + excluded.files_deleted,
                 lines_indexed = lines_indexed + excluded.lines_indexed,
                 symbols_indexed = symbols_indexed + excluded.symbols_indexed,
                 bytes_raw = bytes_raw + excluded.bytes_raw,
                 bytes_compressed = bytes_compressed + excluded.bytes_compressed,
                 last_indexed_at = excluded.last_indexed_at,
                 last_elapsed_ms = excluded.last_elapsed_ms",
            params![
                record.files_indexed as i64,
                record.files_skipped as i64,
                record.files_deleted as i64,
                record.lines_indexed as i64,
                record.symbols_indexed as i64,
                record.bytes_raw as i64,
                record.bytes_compressed as i64,
                now,
                record.elapsed_ms as i64,
            ],
        )?;
        Ok(())
    }

    /// Index or re-index a single file. Returns `true` if actually indexed,
    /// `false` if the content hash was unchanged (skipped).
    pub fn ingest_file(&self, file: FileIndex<'_>) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        // Hash-skip: if already indexed with identical content, bail early.
        let existing: Option<(i64, Vec<u8>)> = conn
            .query_row(
                "SELECT id, content_hash FROM file_registry WHERE path = ?",
                params![file.rel_path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok();

        if let Some((_, ref stored)) = existing {
            if stored.as_slice() == file.content_hash {
                return Ok(false);
            }
        }

        let old_id = existing.map(|(id, _)| id);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        let tx = conn.transaction()?;

        if let Some(oid) = old_id {
            tx.execute("DELETE FROM line_index WHERE file_id = ?", params![oid])?;
            tx.execute("DELETE FROM symbol_index WHERE file_id = ?", params![oid])?;
        }

        tx.execute(
            "INSERT OR REPLACE INTO file_registry
                 (path, language, mtime_ns, content_hash, last_indexed_at, byte_size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                file.rel_path,
                file.lang,
                file.mtime_ns,
                file.content_hash,
                now,
                file.byte_size
            ],
        )?;
        let file_id = tx.last_insert_rowid();

        {
            let mut stmt = tx.prepare(
                "INSERT INTO line_index(file_id, line_number, content) VALUES (?1, ?2, ?3)",
            )?;
            for (line_num, content) in file.lines {
                stmt.execute(params![file_id, line_num, content.as_str()])?;
            }
        }

        if !file.symbols.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO symbol_index
                     (file_id, symbol_name, symbol_kind, start_line, end_line, signature, body_compressed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for s in file.symbols {
                stmt.execute(params![
                    file_id,
                    s.name,
                    s.kind.as_str(),
                    s.start_line,
                    s.end_line,
                    s.signature,
                    s.body_compressed,
                ])?;
            }
        }

        tx.commit()?;
        Ok(true)
    }

    pub fn find_symbols(
        &self,
        name: &str,
        kind: Option<&str>,
        fuzzy: bool,
        limit: usize,
    ) -> Result<Vec<SymbolHit>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let escaped = name.replace('"', "\"\"");
        let match_expr = if fuzzy {
            format!("{escaped}*")
        } else {
            format!("\"{escaped}\"")
        };

        let mut stmt = conn.prepare_cached(
            "SELECT fr.path, si.symbol_name, si.symbol_kind,
                    si.start_line, si.end_line, si.signature
             FROM symbol_index si
             JOIN file_registry fr ON fr.id = si.file_id
             WHERE si.symbol_name MATCH ?1
               AND (?2 IS NULL OR si.symbol_kind = ?2)
             ORDER BY rank
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![match_expr, kind, limit as i64], |row| {
            Ok(SymbolHit {
                path: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                start_line: row.get::<_, i64>(3)? as u32,
                end_line: row.get::<_, i64>(4)? as u32,
                signature: row.get(5)?,
            })
        })?;

        rows.map(|r| r.map_err(anyhow::Error::from)).collect()
    }

    pub fn delete_file(&self, rel_path: &str) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let file_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM file_registry WHERE path = ?1",
                params![rel_path],
                |row| row.get(0),
            )
            .ok();

        let Some(file_id) = file_id else {
            return Ok(false);
        };

        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM line_index WHERE file_id = ?1",
            params![file_id],
        )?;
        tx.execute(
            "DELETE FROM symbol_index WHERE file_id = ?1",
            params![file_id],
        )?;
        tx.execute("DELETE FROM file_registry WHERE id = ?1", params![file_id])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn indexed_paths(&self) -> Result<HashSet<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        let mut stmt = conn.prepare_cached("SELECT path FROM file_registry")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|r| r.map_err(anyhow::Error::from)).collect()
    }

    pub fn symbol_count(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        Ok(conn.query_row("SELECT count(*) FROM symbol_index", [], |row| row.get(0))?)
    }

    pub fn search_lines(
        &self,
        query: &str,
        lang: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LineMatch>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let mut stmt = conn.prepare_cached(
            "SELECT fr.path, li.line_number, li.content
             FROM line_index li
             JOIN file_registry fr ON fr.id = li.file_id
             WHERE li.content MATCH ?1
               AND (?2 IS NULL OR fr.language = ?2)
             ORDER BY rank
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![query, lang, limit as i64], |row| {
            Ok(LineMatch {
                path: row.get(0)?,
                line: row.get::<_, i64>(1)? as u32,
                content: row.get(2)?,
            })
        })?;

        rows.map(|r| r.map_err(anyhow::Error::from)).collect()
    }

    pub fn search_lines_fallback(
        &self,
        needle: &str,
        lang: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LineMatch>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let mut stmt = conn.prepare_cached(
            "SELECT fr.path, li.line_number, li.content
             FROM line_index li
             JOIN file_registry fr ON fr.id = li.file_id
             WHERE instr(li.content, ?1) > 0
               AND (?2 IS NULL OR fr.language = ?2)
             ORDER BY fr.path, li.line_number
             LIMIT ?3",
        )?;

        let rows = stmt.query_map(params![needle, lang, limit as i64], |row| {
            Ok(LineMatch {
                path: row.get(0)?,
                line: row.get::<_, i64>(1)? as u32,
                content: row.get(2)?,
            })
        })?;

        rows.map(|r| r.map_err(anyhow::Error::from)).collect()
    }

    pub fn file_count(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        Ok(conn.query_row("SELECT count(*) FROM file_registry", [], |row| row.get(0))?)
    }

    pub fn line_count(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;
        Ok(conn.query_row("SELECT count(*) FROM line_index", [], |row| row.get(0))?)
    }

    pub fn stats_summary(&self) -> Result<StatsSummary> {
        let current_files = self.file_count()?;
        let current_lines = self.line_count()?;
        let current_symbols = self.symbol_count()?;

        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("db lock poisoned"))?;

        let current_bytes_raw = conn.query_row(
            "SELECT COALESCE(sum(byte_size), 0) FROM file_registry",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let current_bytes_compressed = conn.query_row(
            "SELECT COALESCE(sum(length(content)), 0) FROM line_index",
            [],
            |row| row.get::<_, i64>(0),
        )?;

        let stats = conn
            .query_row(
                "SELECT files_indexed, files_skipped, files_deleted, lines_indexed,
                        symbols_indexed, last_indexed_at, last_elapsed_ms
                 FROM index_stats WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                },
            )
            .unwrap_or((0, 0, 0, 0, 0, 0, 0));

        Ok(StatsSummary {
            current_files,
            current_lines,
            current_symbols,
            current_bytes_raw,
            current_bytes_compressed,
            files_indexed: stats.0,
            files_skipped: stats.1,
            files_deleted: stats.2,
            lines_indexed: stats.3,
            symbols_indexed: stats.4,
            last_indexed_at: stats.5,
            last_elapsed_ms: stats.6,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("lcci-{name}-{unique}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn delete_file_removes_registry_lines_and_symbols() {
        let root = temp_root("delete");
        let db = Db::open(&root).unwrap();
        let lines = [(1, "pub fn deleted_symbol() {}".to_string())];
        db.ingest_file(FileIndex {
            rel_path: "src/lib.rs",
            lang: "rust",
            mtime_ns: 0,
            content_hash: b"hash",
            byte_size: 12,
            lines: &lines,
            symbols: &[],
        })
        .unwrap();

        assert_eq!(db.file_count().unwrap(), 1);
        assert_eq!(db.line_count().unwrap(), 1);
        assert!(db.delete_file("src/lib.rs").unwrap());
        assert_eq!(db.file_count().unwrap(), 0);
        assert_eq!(db.line_count().unwrap(), 0);
        assert!(db
            .search_lines_fallback("deleted_symbol", None, 10)
            .unwrap()
            .is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fallback_search_finds_literal_punctuation() {
        let root = temp_root("fallback");
        let db = Db::open(&root).unwrap();
        let lines = [(1, "let path = \"src/lib.rs\";".to_string())];
        db.ingest_file(FileIndex {
            rel_path: "src/lib.rs",
            lang: "rust",
            mtime_ns: 0,
            content_hash: b"hash",
            byte_size: 12,
            lines: &lines,
            symbols: &[],
        })
        .unwrap();

        let hits = db.search_lines_fallback("src/lib.rs", None, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/lib.rs");

        fs::remove_dir_all(root).unwrap();
    }
}
