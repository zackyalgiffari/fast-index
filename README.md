# Fast Index

Fast Index is a local Rust MCP server for Claude Code. It builds a compact SQLite FTS5 index of a repository, strips low-value context from search results, and exposes code lookup through MCP tools instead of broad shell search.

## Features

- Fast full-text code search backed by SQLite FTS5.
- Token-aware line compression with comment stripping, whitespace trimming, and 120-character truncation.
- Tree-sitter symbol lookup for Rust, TypeScript, JavaScript, Python, and Go.
- Claude Code MCP integration through a project-scoped `.mcp.json`.
- Background filesystem watcher that keeps the index current.
- CLI commands for indexing, search, symbols, stats, diagnostics, and watch mode.

## Quick Start

Prerequisites:

- Rust stable toolchain
- Claude Code CLI, if you want MCP integration
- `gh`, if you want to manage GitHub repository settings

Build and test:

```bash
cargo test
cargo build --release
```

Create the local index:

```bash
cargo run -- index --root .
cargo run -- doctor
```

Run a search:

```bash
cargo run -- search search_codebase
cargo run -- symbol run_doctor
```

## Claude Code Setup

This repository includes a project-scoped MCP config:

```json
{
  "mcpServers": {
    "lcci-search": {
      "type": "stdio",
      "command": "bash",
      "args": ["./scripts/lcci-mcp"],
      "env": {}
    }
  }
}
```

The launcher prefers `target/release/lcci serve` and falls back to `cargo run --quiet -- serve`.

Validate the MCP server:

```bash
cargo build --release
claude mcp list
claude mcp get lcci-search
```

Inside Claude Code, run `/mcp` and confirm `lcci-search` is connected.

## CLI Usage

```bash
lcci serve
lcci index --root .
lcci watch --root .
lcci search <query>
lcci search <literal> --use-regex-fallback
lcci symbol <name>
lcci stats
lcci doctor
```

Notes:

- `serve` starts the MCP server and a background watcher.
- `watch` is useful for standalone validation.
- `search --use-regex-fallback` uses literal SQLite matching for patterns that do not fit FTS5 well.
- The index database is stored in `.lcci/index.db` and is not meant to be committed.

## Development

Run the standard validation set before opening a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

Useful local checks:

```bash
cargo run -- index --root .
cargo run -- stats
cargo run -- doctor
```

## Repository Layout

- `src/main.rs`: CLI entrypoint.
- `src/server.rs`: MCP tools and stdio server.
- `src/ingest.rs`: repository scanner and index updater.
- `src/compress.rs`: token compression logic.
- `src/db.rs`: SQLite schema and query layer.
- `src/watch.rs`: filesystem watcher.
- `scripts/lcci-mcp`: Claude Code launcher.

## License

Licensed under the MIT License. See [LICENSE](LICENSE).
