# Lean-Context Code Indexer (LCCI) MCP

## 1. Executive Summary

LCCI is a local Rust MCP server for Claude Code that replaces broad shell search with a token-optimized SQLite FTS5 index. It indexes source files, compresses searchable code lines, exposes MCP tools for code lookup, and keeps the index fresh while Claude Code is running.

## 2. Product Requirements

### Functional Requirements

- **FR-1 Automatic ingestion:** recursively index repository files while respecting `.gitignore`, `.ignore`, and built-in build-artifact exclusions.
- **FR-2 Fast full-text search:** query indexed code through SQLite FTS5.
- **FR-3 Token compression:** strip non-preserved comments, trim whitespace, collapse blank runs in symbol bodies, and truncate long lines to 120 characters with `[...truncated...]`.
- **FR-4 MCP tools:** expose `search_codebase` and `find_symbol` over stdio MCP.
- **FR-5 Claude Code interception:** provide project-scoped MCP config and `CLAUDE.md` guardrails so Claude Code uses LCCI for repository search.
- **FR-6 Index freshness:** watch filesystem changes and upsert/delete affected files.
- **FR-7 Fallback matching:** provide literal SQLite fallback search through `use_regex_fallback`.
- **FR-8 Stats and diagnostics:** provide `stats` and `doctor` commands for local validation.

### Non-Functional Requirements

- Runs locally with no cloud infrastructure.
- Keeps MCP stdout reserved for JSON-RPC.
- Avoids indexing `.git`, `.lcci`, `target`, `node_modules`, `dist`, `build`, and ignored files.
- Uses release binary through `scripts/lcci-mcp` when available, with a Cargo fallback for development checkouts.

## 3. Architecture

```text
Claude Code
  -> MCP stdio server (`lcci serve`)
  -> SQLite `.lcci/index.db`
  -> compressed line index + symbol index
  -> token-optimized results
```

### Storage

- `file_registry`: path, language, mtime, hash, byte size, last indexed timestamp.
- `line_index`: compressed searchable code lines using SQLite FTS5.
- `symbol_index`: parsed functions/types/classes and compressed symbol bodies using SQLite FTS5.
- `index_stats`: cumulative ingest/deletion counters and last-run metrics.

### Commands

- `lcci serve`: start MCP server and background watcher.
- `lcci index --root .`: run a full index pass.
- `lcci watch --root .`: run full index, then keep watching.
- `lcci search <query>`: CLI search equivalent to `search_codebase`.
- `lcci symbol <name>`: CLI lookup equivalent to `find_symbol`.
- `lcci stats`: print current and lifetime index/compression stats.
- `lcci doctor`: validate DB presence, schema, counts, and a search probe.

## 4. Implementation Status

- **Storage and ingestion:** implemented in Rust with `rusqlite`, `ignore`, and `blake3`.
- **Compression:** implemented for indexed lines and symbol bodies, including safe 120-character truncation.
- **Symbol parsing:** implemented with tree-sitter grammars for Rust, TypeScript, JavaScript, Python, and Go.
- **MCP:** implemented with `rmcp`, stdio transport, `search_codebase`, and `find_symbol`.
- **Claude Code setup:** implemented with `.mcp.json`, `CLAUDE.md`, and `scripts/lcci-mcp`.
- **Watcher:** implemented with `notify` and `notify-debouncer-full`.
- **Fallback search:** implemented as literal SQLite string matching through `use_regex_fallback`.
- **Stats/doctor:** implemented through `lcci stats` and `lcci doctor`; stats reports current compression plus lifetime operation counters.

## 5. Validation Checklist

Run:

```bash
rtk cargo test
rtk cargo build --release
rtk cargo run -- index --root .
rtk cargo run -- stats
rtk cargo run -- doctor
rtk cargo run -- search search_codebase
rtk cargo run -- search src/server.rs --use-regex-fallback
rtk claude mcp list
rtk claude mcp get lcci-search
```

Manual Claude Code validation:

- Run `/mcp` and confirm `lcci-search` is connected.
- Ask Claude Code to find a code reference and confirm it uses `search_codebase`.
- Ask Claude Code to find a named symbol and confirm it uses `find_symbol`.
