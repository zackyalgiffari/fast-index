use std::{
    collections::HashSet,
    fmt,
    path::Path,
    sync::{mpsc, Arc, Mutex},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use ignore::WalkBuilder;

use crate::{
    compress,
    db::{Db, FileIndex, IngestRunRecord},
    parse::{LangParsers, ParsedFile, Symbol},
    util::lang,
};

struct FileData {
    rel_path: String,
    mtime_ns: i64,
    byte_size: i64,
    lang_str: String,
    hash: Vec<u8>,
    lines: Vec<(u32, String)>,
    symbols: Vec<Symbol>,
    bytes_raw: u64,
    bytes_compressed: u64,
}

#[derive(Default)]
pub struct IngestStats {
    pub files_indexed: u64,
    pub files_skipped: u64,
    pub lines_indexed: u64,
    pub symbols_indexed: u64,
    pub files_deleted: u64,
    pub bytes_raw: u64,
    pub bytes_compressed: u64,
    pub elapsed_ms: u64,
}

impl fmt::Display for IngestStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ratio = if self.bytes_raw > 0 {
            let saved = self.bytes_raw.saturating_sub(self.bytes_compressed);
            (saved as f64 / self.bytes_raw as f64) * 100.0
        } else {
            0.0
        };
        write!(
            f,
            "indexed {} files ({} skipped), {} lines, {} symbols ({}B → {}B, {:.1}% smaller) in {}ms",
            self.files_indexed,
            self.files_skipped,
            self.lines_indexed,
            self.symbols_indexed,
            self.bytes_raw,
            self.bytes_compressed,
            ratio,
            self.elapsed_ms
        )?;
        if self.files_deleted > 0 {
            write!(f, ", deleted {} stale files", self.files_deleted)?;
        }
        Ok(())
    }
}

pub struct Ingestor {
    db: Arc<Db>,
}

impl Ingestor {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Walk `root` respecting `.gitignore`, hash each text file, and ingest
    /// changed files into SQLite. Returns stats. Blocking; call via
    /// `tokio::task::spawn_blocking` when used from async code.
    pub fn run_full(&self, root: &Path) -> Result<IngestStats> {
        let start = std::time::Instant::now();
        let (tx, rx) = mpsc::channel::<FileData>();
        let root_arc = Arc::new(root.to_path_buf());
        let seen = Arc::new(Mutex::new(HashSet::<String>::new()));

        // Single writer thread — SQLite is single-writer.
        let db = Arc::clone(&self.db);
        let writer = std::thread::spawn(move || -> Result<(u64, u64, u64, u64, u64, u64)> {
            let (
                mut indexed,
                mut skipped,
                mut total_lines,
                mut total_symbols,
                mut bytes_raw,
                mut bytes_compressed,
            ) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            for fd in rx {
                let n = fd.lines.len() as u64;
                let sym_n = fd.symbols.len() as u64;
                match db.ingest_file(FileIndex {
                    rel_path: &fd.rel_path,
                    lang: &fd.lang_str,
                    mtime_ns: fd.mtime_ns,
                    content_hash: &fd.hash,
                    byte_size: fd.byte_size,
                    lines: &fd.lines,
                    symbols: &fd.symbols,
                }) {
                    Ok(true) => {
                        indexed += 1;
                        total_lines += n;
                        total_symbols += sym_n;
                        bytes_raw += fd.bytes_raw;
                        bytes_compressed += fd.bytes_compressed;
                    }
                    Ok(false) => {
                        skipped += 1;
                    }
                    Err(e) => {
                        tracing::warn!("ingest error for {}: {e}", fd.rel_path);
                    }
                }
            }
            Ok((
                indexed,
                skipped,
                total_lines,
                total_symbols,
                bytes_raw,
                bytes_compressed,
            ))
        });

        // Parallel filesystem walker — sends FileData to the writer.
        let seen_for_walk = Arc::clone(&seen);
        WalkBuilder::new(root).build_parallel().run(move || {
            let tx = tx.clone();
            let root = Arc::clone(&root_arc);
            let seen = Arc::clone(&seen_for_walk);
            let mut parsers = LangParsers::new();
            Box::new(move |result| {
                let entry = match result {
                    Ok(e) => e,
                    Err(_) => return ignore::WalkState::Continue,
                };

                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return ignore::WalkState::Continue;
                }

                if let Ok(Some(fd)) = load_file(root.as_ref(), entry.path(), &mut parsers) {
                    if let Ok(mut seen) = seen.lock() {
                        seen.insert(fd.rel_path.clone());
                    }
                    let _ = tx.send(fd);
                }

                ignore::WalkState::Continue
            })
        });
        // All senders (tx in factory + clones in per-thread closures) are
        // dropped when `run()` returns, closing the channel and signalling
        // the writer thread to finish.

        let (indexed, skipped, lines_indexed, symbols_indexed, bytes_raw, bytes_compressed) =
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("ingest writer thread panicked"))??;

        let seen = Arc::try_unwrap(seen)
            .map_err(|_| anyhow::anyhow!("ingest seen-path tracker still shared"))?
            .into_inner()
            .map_err(|_| anyhow::anyhow!("ingest seen-path tracker lock poisoned"))?;
        let mut deleted = 0u64;
        for path in self.db.indexed_paths()? {
            if !seen.contains(&path) && self.db.delete_file(&path)? {
                deleted += 1;
            }
        }

        let stats = IngestStats {
            files_indexed: indexed,
            files_skipped: skipped,
            files_deleted: deleted,
            lines_indexed,
            symbols_indexed,
            bytes_raw,
            bytes_compressed,
            elapsed_ms: start.elapsed().as_millis() as u64,
        };
        self.db.record_ingest_run(IngestRunRecord {
            files_indexed: stats.files_indexed,
            files_skipped: stats.files_skipped,
            files_deleted: stats.files_deleted,
            lines_indexed: stats.lines_indexed,
            symbols_indexed: stats.symbols_indexed,
            bytes_raw: stats.bytes_raw,
            bytes_compressed: stats.bytes_compressed,
            elapsed_ms: stats.elapsed_ms,
        })?;
        Ok(stats)
    }

    pub fn upsert_path(&self, root: &Path, path: &Path) -> Result<IngestStats> {
        let start = std::time::Instant::now();
        let mut parsers = LangParsers::new();
        let Some(fd) = load_file(root, path, &mut parsers)? else {
            let deleted = rel_path(root, path)
                .map(|p| self.db.delete_file(&p))
                .transpose()?
                .unwrap_or(false) as u64;
            let stats = IngestStats {
                files_deleted: deleted,
                elapsed_ms: start.elapsed().as_millis() as u64,
                ..Default::default()
            };
            self.db.record_ingest_run(IngestRunRecord {
                files_indexed: 0,
                files_skipped: 0,
                files_deleted: deleted,
                lines_indexed: 0,
                symbols_indexed: 0,
                bytes_raw: 0,
                bytes_compressed: 0,
                elapsed_ms: stats.elapsed_ms,
            })?;
            return Ok(stats);
        };

        let lines_indexed = fd.lines.len() as u64;
        let symbols_indexed = fd.symbols.len() as u64;
        let bytes_raw = fd.bytes_raw;
        let bytes_compressed = fd.bytes_compressed;
        let changed = self.db.ingest_file(FileIndex {
            rel_path: &fd.rel_path,
            lang: &fd.lang_str,
            mtime_ns: fd.mtime_ns,
            content_hash: &fd.hash,
            byte_size: fd.byte_size,
            lines: &fd.lines,
            symbols: &fd.symbols,
        })?;

        let stats = IngestStats {
            files_indexed: changed as u64,
            files_skipped: (!changed) as u64,
            lines_indexed: if changed { lines_indexed } else { 0 },
            symbols_indexed: if changed { symbols_indexed } else { 0 },
            bytes_raw: if changed { bytes_raw } else { 0 },
            bytes_compressed: if changed { bytes_compressed } else { 0 },
            elapsed_ms: start.elapsed().as_millis() as u64,
            ..Default::default()
        };
        self.db.record_ingest_run(IngestRunRecord {
            files_indexed: stats.files_indexed,
            files_skipped: stats.files_skipped,
            files_deleted: 0,
            lines_indexed: stats.lines_indexed,
            symbols_indexed: stats.symbols_indexed,
            bytes_raw: stats.bytes_raw,
            bytes_compressed: stats.bytes_compressed,
            elapsed_ms: stats.elapsed_ms,
        })?;
        Ok(stats)
    }
}

fn load_file(root: &Path, path: &Path, parsers: &mut LangParsers) -> Result<Option<FileData>> {
    if !is_indexable_path(root, path) {
        return Ok(None);
    }

    let meta = path
        .metadata()
        .with_context(|| format!("metadata for {}", path.display()))?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Ok(None);
    }

    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if bytes[..bytes.len().min(8192)].contains(&0u8) {
        return Ok(None);
    }

    let Some(rel_path) = rel_path(root, path) else {
        return Ok(None);
    };
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    let hash = blake3::hash(&bytes).as_bytes().to_vec();
    let content = String::from_utf8_lossy(&bytes).into_owned();
    let detected = lang::detect(path);

    let parsed = if detected.has_grammar() {
        parsers.parse_file(detected, &content)
    } else {
        ParsedFile {
            symbols: Vec::new(),
            comment_spans: Vec::new(),
        }
    };
    let lines = compress::compress_lines(&content, &parsed.comment_spans);
    let bytes_compressed = lines.iter().map(|(_, line)| line.len() as u64).sum::<u64>();

    Ok(Some(FileData {
        rel_path,
        mtime_ns,
        byte_size: meta.len() as i64,
        lang_str: lang::as_str(detected).to_owned(),
        hash,
        lines,
        symbols: parsed.symbols,
        bytes_raw: content.len() as u64,
        bytes_compressed,
    }))
}

fn rel_path(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

fn is_indexable_path(root: &Path, path: &Path) -> bool {
    if path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some(".git" | ".lcci" | "target" | "node_modules" | "dist" | "build")
        )
    }) {
        return false;
    }

    let mut builder = WalkBuilder::new(path);
    builder
        .parents(true)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true);
    builder.build().filter_map(Result::ok).any(|entry| {
        entry.path() == path
            && entry.file_type().is_some_and(|t| t.is_file())
            && entry.path().starts_with(root)
    })
}
