# Base Operational Guardrails

- Use the `search_codebase` MCP tool for code/text search across this repository.
- Use the `find_symbol` MCP tool when locating named functions, methods, structs, enums, traits, classes, interfaces, type aliases, or other symbols.
- Do not use broad shell searches such as recursive `grep`, `egrep`, `rg`, `find`, or multi-file `cat` loops for code discovery.
- Shell commands are still allowed for builds, tests, git/package-manager operations, and targeted file reads after LCCI has identified the relevant path.
- Keep MCP server stdout reserved for JSON-RPC. Diagnostics and logging must go to stderr.
