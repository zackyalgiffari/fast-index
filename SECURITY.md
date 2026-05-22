# Security Policy

## Supported Versions

Security fixes target the default branch. This project is pre-1.0, so older versions are not guaranteed to receive patches.

## Reporting a Vulnerability

Please do not open a public issue for a vulnerability.

Use GitHub private vulnerability reporting if available, or contact the maintainer through GitHub. Include:

- A description of the issue.
- Steps to reproduce.
- Impact and affected environments.
- Any suggested fix, if known.

## Scope

In scope:

- MCP server behavior that could expose unintended data.
- Unsafe filesystem indexing behavior.
- Dependency vulnerabilities with practical impact.

Out of scope:

- Issues requiring arbitrary local code execution by an already trusted user.
- Denial of service from intentionally indexing very large or hostile repositories outside normal use.
