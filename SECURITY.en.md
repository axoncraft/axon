# Security Policy

**Read this in other languages:** [简体中文](./SECURITY.md)

## Supported versions

Axon ships via a stable launcher and an immutable version tree. Security fixes are delivered only to the latest release.

| Version | Support status |
|---|---|
| Latest release (`0.0.17` line) | Receives security fixes |
| Older versions | No backports; upgrade to the latest release first |

See the [documentation index](./docs/en/README.md) or run `axon upgrade`.

## Reporting a vulnerability

Do not report security vulnerabilities through public Issues. Prefer GitHub private vulnerability reporting:

https://github.com/axoncraft/axon/security/advisories/new

If GitHub private reporting is unavailable, email the maintainer address listed in the Chinese [SECURITY.md](./SECURITY.md).

Please include as much as possible:

- Affected version (`axon --version` output) and operating system
- Reproduction steps or a minimal reproducer
- Impact assessment: remotely triggerable, requires local interaction, or involves credentials
- Relevant logs or diagnostics (redacted before submission)

## Response process

| Stage | Target timeline |
|---|---|
| Acknowledge receipt and give an initial assessment | Within 3 business days |
| Complete impact analysis and remediation plan | Within 10 business days |
| Publish the fix and credit the reporter as requested | Depends on fix complexity and release window |

These are targets rather than contractual commitments; complex cases receive progress updates in the private report. Do not disclose vulnerability details publicly until a fix is released.

## Scope

- Credential and key handling: reading, persistence, and log leakage of API keys, gateway tokens, and MCP OAuth credentials
- Gateway and daemon: HTTP/WebSocket authentication bypass, cross-workspace or cross-session privilege escalation, path traversal
- Tool execution boundary: escapes from shell and file tools, permission-check bypass, unintended command execution
- Desktop: unauthorized Tauri IPC invocation, exploitable local file association and external-open paths
- Dependencies and supply chain: known high-severity vulnerabilities in direct dependencies

## Out of scope

- Attacks requiring local administrator privileges, physical access, or an already compromised terminal
- Social engineering, phishing, and attacks against maintainers personally
- Implementation flaws in third-party model providers, MCP servers, or Skills themselves (report to the respective project)
- Local debug configurations with authentication disabled and bound solely to loopback

## Secure usage recommendations

- Write keys only to `.env` in the user configuration directory; never commit them or paste them into public Issues
- Apply least privilege to gateway tokens and MCP OAuth credentials and rotate them regularly
- After upgrading, confirm `axon --version` matches the daemon version to avoid CLI/daemon version skew
