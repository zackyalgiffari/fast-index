use std::sync::Arc;

use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
    transport::stdio,
    ServerHandler, ServiceExt,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::db::Db;

#[derive(Clone)]
pub struct Lcci {
    tool_router: ToolRouter<Self>,
    db: Arc<Db>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SearchParams {
    /// FTS5 MATCH expression (supports AND/OR, prefix*, "phrase"). Required.
    pub query: String,
    /// Filter by language: 'rust', 'typescript', 'javascript', 'python', 'go'
    pub lang: Option<String>,
    /// Path glob filter, e.g. 'src/**/*.rs' or '*.go'
    pub path_glob: Option<String>,
    /// Maximum matches to return (default 50, max 500)
    pub limit: Option<u32>,
    /// Treat query as a literal string (escape FTS5 metacharacters)
    pub literal: Option<bool>,
    /// Use standard SQLite literal string matching instead of FTS5 MATCH.
    pub use_regex_fallback: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
pub struct FindSymbolParams {
    /// Symbol name (function, class, struct, etc.)
    pub name: String,
    /// Optional kind filter: 'function'|'method'|'class'|'struct'|'enum'|'trait'|'interface'|'type'
    pub kind: Option<String>,
    /// Prefix match instead of exact (default false)
    pub fuzzy: Option<bool>,
    /// Max hits (default 50, max 200)
    pub limit: Option<u32>,
}

impl Lcci {
    pub fn new(db: Arc<Db>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            db,
        }
    }
}

#[tool_router]
impl Lcci {
    #[tool(
        name = "search_codebase",
        description = "Full-text search across the indexed codebase. Returns compressed line matches grouped by file. Use this instead of Bash `grep`/`rg`/`ag`."
    )]
    async fn search_codebase(
        &self,
        Parameters(SearchParams {
            query,
            lang,
            path_glob,
            limit,
            literal,
            use_regex_fallback,
        }): Parameters<SearchParams>,
    ) -> String {
        let db = Arc::clone(&self.db);
        let limit = (limit.unwrap_or(50)).min(500) as usize;
        let use_fallback = use_regex_fallback.unwrap_or(false);
        let effective_query = if literal.unwrap_or(false) {
            format!("\"{}\"", query.replace('"', "\"\""))
        } else {
            query.clone()
        };

        let result = tokio::task::spawn_blocking(move || {
            if use_fallback {
                db.search_lines_fallback(&query, lang.as_deref(), limit)
            } else {
                db.search_lines(&effective_query, lang.as_deref(), limit)
            }
        })
        .await;

        match result {
            Err(e) => format!("internal error: {e}"),
            Ok(Err(e)) => format!("search error: {e}"),
            Ok(Ok(matches)) => {
                if matches.is_empty() {
                    return "no matches found".to_string();
                }
                render_line_matches(matches, path_glob.as_deref())
            }
        }
    }

    #[tool(
        name = "find_symbol",
        description = "Jump directly to a function/method/class/struct/enum/trait/interface/type by name. Returns path, line range, kind, and signature. Use this instead of Bash `grep` when you know the symbol name."
    )]
    async fn find_symbol(
        &self,
        Parameters(FindSymbolParams {
            name,
            kind,
            fuzzy,
            limit,
        }): Parameters<FindSymbolParams>,
    ) -> String {
        let db = Arc::clone(&self.db);
        let limit = (limit.unwrap_or(50)).min(200) as usize;
        let fuzzy = fuzzy.unwrap_or(false);

        let result = tokio::task::spawn_blocking(move || {
            db.find_symbols(&name, kind.as_deref(), fuzzy, limit)
        })
        .await;

        match result {
            Err(e) => format!("internal error: {e}"),
            Ok(Err(e)) => format!("symbol lookup error: {e}"),
            Ok(Ok(hits)) => {
                if hits.is_empty() {
                    return "no symbols found".to_string();
                }
                let n = hits.len();
                let mut out = String::with_capacity(n * 100);
                for h in &hits {
                    out.push_str(&format!(
                        "{}:{}-{}: {} {} — {}\n",
                        h.path, h.start_line, h.end_line, h.kind, h.name, h.signature
                    ));
                }
                out.push_str(&format!("--- {n} symbols ---"));
                out
            }
        }
    }
}

fn render_line_matches(matches: Vec<crate::db::LineMatch>, path_glob: Option<&str>) -> String {
    let filtered: Vec<_> = match path_glob {
        Some(pat) => matches
            .into_iter()
            .filter(|m| simple_glob_match(pat, &m.path))
            .collect(),
        None => matches,
    };
    if filtered.is_empty() {
        return "no matches (after path filter)".to_string();
    }
    let n = filtered.len();
    let mut out = String::with_capacity(n * 80);
    for m in &filtered {
        out.push_str(&m.path);
        out.push(':');
        out.push_str(&m.line.to_string());
        out.push_str(": ");
        out.push_str(&m.content);
        out.push('\n');
    }
    out.push_str(&format!("--- {n} matches ---"));
    out
}

#[tool_handler]
impl ServerHandler for Lcci {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "Search this repository through compressed code index tools.".to_string(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}

pub async fn run() -> anyhow::Result<()> {
    let root = std::env::current_dir()?;
    let db = Arc::new(Db::open(&root)?);

    // Background watcher — MCP server starts immediately; results may be
    // partial or empty if a search arrives before the initial ingest completes.
    let root_clone = root.clone();
    let db_clone = Arc::clone(&db);
    tokio::task::spawn_blocking(move || match crate::watch::run(&root_clone, db_clone) {
        Ok(()) => tracing::info!("watcher stopped"),
        Err(e) => tracing::error!("watcher failed: {e}"),
    });

    tracing::info!("lcci serve — MCP stdio server ready");
    let service = Lcci::new(db).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// Minimal glob match: handles `**/*.ext`, `src/**`, `*.ext`, literal contains.
fn simple_glob_match(pattern: &str, path: &str) -> bool {
    if let Some((prefix, suffix)) = pattern.split_once("**") {
        let prefix = prefix.trim_end_matches('/');
        let suffix = suffix.trim_start_matches('/');
        (prefix.is_empty() || path.starts_with(prefix))
            && (suffix.is_empty() || path.ends_with(suffix))
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        path.ends_with(suffix)
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        path.starts_with(prefix)
    } else {
        path.contains(pattern)
    }
}
