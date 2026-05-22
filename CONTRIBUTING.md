# Contributing

Thanks for helping improve Fast Index.

## Development Setup

1. Install Rust stable.
2. Clone the repository.
3. Run the validation suite:

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

## Pull Requests

- Keep changes focused and explain the user-facing impact.
- Add or update tests for behavior changes.
- Update documentation when CLI behavior, MCP tools, or setup steps change.
- Do not commit `.lcci/`, `target/`, editor state, or other generated files.

## Issues

When reporting a bug, include:

- Operating system and shell.
- Rust version.
- Claude Code version, if MCP behavior is involved.
- The command that failed.
- Relevant output from `lcci doctor`.

## Code Style

Use the repository defaults:

```bash
cargo fmt
cargo clippy --all-targets --all-features -- -D warnings
```
