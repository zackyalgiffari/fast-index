mod compress;
mod db;
mod ingest;
mod parse;
mod server;
mod util;
mod watch;

use anyhow::{bail, Context};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "lcci",
    version,
    about = "Lean-Context Code Indexer — fast, token-efficient code search for Claude Code"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the MCP stdio server. This is what `claude mcp add` invokes.
    Serve,

    /// Build a fresh full index of the repo.
    Index {
        #[arg(long, default_value = ".")]
        root: String,
    },

    /// Run a search_codebase query from the terminal (pretty-printed).
    Search {
        query: String,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        literal: bool,
        #[arg(long = "use-regex-fallback")]
        use_regex_fallback: bool,
    },

    /// Look up a symbol by name (function/class/struct/etc).
    Symbol {
        name: String,
        #[arg(long)]
        kind: Option<String>,
    },

    /// Print lifetime token-savings stats — the `rtk gain` analog.
    Stats,

    /// Health check: DB present? schema current? watcher alive?
    Doctor,

    /// Build the index and keep it fresh with filesystem events.
    Watch {
        #[arg(long, default_value = ".")]
        root: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stderr-only logging — stdout is reserved for MCP JSON-RPC.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    match Cli::parse().cmd {
        Cmd::Serve => server::run().await,
        Cmd::Index { root } => {
            let path = std::path::Path::new(&root);
            let db = std::sync::Arc::new(db::Db::open(path)?);
            let stats = ingest::Ingestor::new(db).run_full(path)?;
            println!("{stats}");
            Ok(())
        }
        Cmd::Search {
            query,
            lang,
            literal,
            use_regex_fallback,
        } => {
            let db = db::Db::open(&std::env::current_dir()?)?;
            let effective_query = if literal {
                format!("\"{}\"", query.replace('"', "\"\""))
            } else {
                query.clone()
            };
            let matches = if use_regex_fallback {
                db.search_lines_fallback(&query, lang.as_deref(), 50)?
            } else {
                db.search_lines(&effective_query, lang.as_deref(), 50)?
            };
            if matches.is_empty() {
                println!("no matches found");
            } else {
                for m in &matches {
                    println!("{}:{}: {}", m.path, m.line, m.content);
                }
                println!("--- {} matches ---", matches.len());
            }
            Ok(())
        }
        Cmd::Symbol { name, kind } => {
            let db = db::Db::open(&std::env::current_dir()?)?;
            let hits = db.find_symbols(&name, kind.as_deref(), false, 50)?;
            if hits.is_empty() {
                println!("no symbols found");
            } else {
                for h in &hits {
                    println!(
                        "{}:{}-{}: {} {} — {}",
                        h.path, h.start_line, h.end_line, h.kind, h.name, h.signature
                    );
                }
                println!("--- {} symbols ---", hits.len());
            }
            Ok(())
        }
        Cmd::Stats => {
            let db = db::Db::open(&std::env::current_dir()?)?;
            print_stats(&db)
        }
        Cmd::Doctor => run_doctor(),
        Cmd::Watch { root } => {
            let path = std::path::Path::new(&root);
            let db = std::sync::Arc::new(db::Db::open(path)?);
            watch::run(path, db)
        }
    }
}

fn print_stats(db: &db::Db) -> anyhow::Result<()> {
    let stats = db.stats_summary().context("load index stats")?;
    let saved = stats
        .current_bytes_raw
        .saturating_sub(stats.current_bytes_compressed);
    let ratio = if stats.current_bytes_raw > 0 {
        (saved as f64 / stats.current_bytes_raw as f64) * 100.0
    } else {
        0.0
    };

    println!("lcci stats");
    println!("current files: {}", stats.current_files);
    println!("current lines: {}", stats.current_lines);
    println!("current symbols: {}", stats.current_symbols);
    println!("current raw bytes: {}", stats.current_bytes_raw);
    println!(
        "current compressed bytes: {}",
        stats.current_bytes_compressed
    );
    println!("current saved bytes: {saved}");
    println!("current saved percent: {ratio:.1}%");
    println!("lifetime indexed files: {}", stats.files_indexed);
    println!("lifetime skipped files: {}", stats.files_skipped);
    println!("lifetime deleted files: {}", stats.files_deleted);
    println!("lifetime indexed lines: {}", stats.lines_indexed);
    println!("lifetime indexed symbols: {}", stats.symbols_indexed);
    println!("last indexed at: {}", stats.last_indexed_at);
    println!("last elapsed ms: {}", stats.last_elapsed_ms);

    Ok(())
}

fn run_doctor() -> anyhow::Result<()> {
    let root = std::env::current_dir().context("resolve current directory")?;
    let db_path = root.join(".lcci").join("index.db");

    println!("lcci doctor");
    println!("root: {}", root.display());

    if !db_path.exists() {
        println!("database: missing ({})", db_path.display());
        println!("next: run `lcci index --root .` before starting Claude Code");
        bail!("index database is missing");
    }
    println!("database: {}", db_path.display());

    let db = db::Db::open(&root).context("open index database")?;
    db.validate_schema().context("validate database schema")?;
    println!("schema: ok");

    let files = db.file_count().context("count indexed files")?;
    let lines = db.line_count().context("count indexed lines")?;
    let symbols = db.symbol_count().context("count indexed symbols")?;
    println!("indexed files: {files}");
    println!("indexed lines: {lines}");
    println!("indexed symbols: {symbols}");

    if files == 0 || lines == 0 {
        println!("next: run `lcci index --root .` to populate the index");
        bail!("index is empty");
    }

    let probe_hits = db
        .search_lines("lcci", None, 1)
        .context("run search probe")?;
    if probe_hits.is_empty() {
        println!("search probe: no matches for `lcci`");
        println!("next: run `lcci index --root .` to refresh the index");
        bail!("search probe returned no matches");
    }

    let first = &probe_hits[0];
    println!(
        "search probe: ok ({}:{}: {})",
        first.path, first.line, first.content
    );
    println!("status: ok");

    Ok(())
}
