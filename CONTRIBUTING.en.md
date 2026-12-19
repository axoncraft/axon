# Contributing to Axon

**Read this in other languages:** [简体中文](./CONTRIBUTING.md)

Thank you for your interest in Axon. Axon is a personal agent and multi-device collaboration platform built in Rust.

---

## 1. Architecture and crate layout

Axon is a Cargo Workspace built on Rust 2024 Edition with 41 `axon-*` crates. It follows **Onion Architecture**: the core domain crate `axon-domain` depends on no CLI, TUI, provider, database, async runtime, or filesystem infrastructure. Boundaries are enforced by Cargo manifests and an architecture gate.

Layers from outside in (the authoritative list is `[workspace].members` in the root `Cargo.toml`):

```text
Entry and host layer
  axon-cli                 CLI parsing, subcommand orchestration, multi-form entry
  axon-desktop             Cross-platform desktop workbench on Tauri 2
  axon-tui-runtime         Full-screen terminal interaction on Ratatui
  axon-launcher            Stable entry point and immutable version tree switching
  axon-daemon              Background host, gateway, and exclusive scheduling

Application and runtime layer
  axon-agent-runtime       Agent loop, tool dispatch, subagent delegation
  axon-session-runtime     Session runtime engine and state distribution
  axon-session             Interaction, Goal, Turn persistence and domain services
  axon-eventlog            Framed, compressed session event log
  axon-memory              Authoritative memory storage and schema
  axon-memory-read         Memory recall and retrieval projection
  axon-memory-write        Memory admission and explicit writes
  axon-memory-ops          Memory governance and self-healing pipeline
  axon-apply               File edit application and safety auditing
  axon-output-filter       Tool output filtering and token savings
  axon-patch-model         Patch data model and pure computation

Protocol and domain layer
  axon-protocol            Shared cross-crate protocol and wire DTOs
  axon-prompts             System prompt templates and assembly
  axon-context-fragments   Dynamic context fragment projection
  axon-domain              Core domain models and contracts (innermost layer)
  axon-config              Config schema, loading, validation, setup transactions
  axon-env                 Runtime environment detection
  axon-persona             Persona core, state machine, and expression policy

Integration adapters
  axon-provider-transport  Provider HTTP/WebSocket transport and streaming
  axon-rustls-provider     Process-wide Rustls TLS certificate provider
  axon-mcp-runtime         External MCP client adapter and tool registration
  axon-voice / axon-voice-bridge / axon-voice-protocol
                           Voice domain models, bridge state machine, frame protocol

Shared infrastructure
  axon-jsonl               JSONL reader/writer foundation
  axon-time                Timestamps and clock abstraction
  axon-process             Subprocess platform isolation and pipe protection
  axon-shell-assoc         System file associations
  axon-fs-walk             High-performance filesystem traversal
  axon-crypto              Encryption, hashing, and signing
  axon-display             Shared terminal and frontend display formatting
  axon-client-identity     Client identity
  axon-turn-view           Turn view model
  axon-webview2-failure    WebView2 failure diagnostics

Test support
  axon-fixtures            Test fixtures and deterministic samples
  axon-test-support        Isolated temporary artifact facility (dev-dependencies only)
```

---

## 2. Core architectural principles

1. **Onion Architecture**: domain models sit at the center and never depend on frameworks, databases, or UI.
2. **SOLID**: single responsibility, open/closed, Liskov substitution, interface segregation, dependency inversion.
3. **Two-state permission verdict**: every tool call is decided uniformly before execution, yielding either `Allowed` (execute and audit) or `Forbidden` (reject with a structured error).
4. **Single-writer boundary**: the daemon owns the main execution flow and all persistent state writes; desktop and frontend only project incremental state and dispatch commands.
5. **Path-agnostic**: never hardcode machine-specific absolute paths (user directories, drive letters, host-specific paths) in source, scripts, configs, docs, or command examples. Use relative paths or environment variables (`$HOME` / `%USERPROFILE%`).

---

## 3. Local development and quality gates

Run the full validation chain locally before committing or opening a pull request:

| Gate | Command | Notes |
|---|---|---|
| **Formatting** | `cargo fmt --all --check` | Rust source style |
| **Static analysis (incl. type check)** | `cargo clippy --workspace --all-targets -- -D warnings` | Zero warnings workspace-wide. Do not run `cargo check` separately: clippy already runs check via clippy-driver, and artifacts are not reusable across drivers |
| **Unit and integration tests** | `cargo test --workspace` | Local gate runs changed crates; CI Linux runs all, Windows/macOS run the 15 crates with platform-conditional compilation |
| **Architecture compliance** | `python tools/check-architecture.py` | Onion layering, naming consistency, ≤ 700 lines per file |
| **Docs and links** | `python tools/check-docs.py` | Zero broken Markdown links, UTF-8 without BOM, product-doc cleanliness |
| **Version consistency** | `python tools/check-versions.py` | Crate versions and Android `versionCode` share one source |
| **Desktop UI contract** | `python tools/check-ui-contract.py` | No em/en dashes, no global scroll listeners, animation and token compliance |
| **Compile-time lint allows** | `python tools/check-lint-allows.py` | Unregistered `#[allow(...)]` / `#![allow(...)]` fail; allowlist in `tools/lint-allowlist.txt` |
| **Isolated gate runner** | `pwsh -File tools/run-gates.ps1` | Runs tests and performance checks in a temporary `USERPROFILE`/`HOME` and runtime root, verifying a real daemon survives; any gate that executes code should go through this entry to avoid contending for the running daemon's lease. Fixed at 6-way build/test concurrency (8-way release builds measured 1333 MB free memory and started swapping). Performance contract is opt-in via `-Perf` |
| **Prompt cache diagnostics** | `python tools/prompt-cache-report.py --since-hours 24` | Not a gate; summarizes cached samples per session, hit rates, prefix stability, and drift. `--dir` points at any sample directory; defaults to `data/prompt-cache-metrics` under the runtime root |

**UI gate scope**: changes under `crates/axon-desktop/ui/**` and `crates/axon-mobile/ui/**` trigger only their respective side. `packages/axon-ui-core/**` is consumed by both clients, so changes there trigger both desktop and mobile `build`, `lint + test`, plus `check-ui-contract.py`.

### Desktop development and build (`crates/axon-desktop/ui`)

Build the frontend before the Rust binary:

```bash
cd crates/axon-desktop/ui
npm ci
npm run lint
npm test
npm run build
cd ../../..
cargo build -p axon-desktop --release --locked
```

---

## 4. Test isolation

`cargo test` must leave the workspace 100% clean with no leftover data:

- Always use `axon_test_support::test_temp_root()` for temporary paths; it returns a thread-exclusive isolated root with automatic cleanup.
- Point test runtime data roots at temporary directories, never inside the repository.
- Explicitly close SQLite connection pools before deleting temporary directories, to avoid Windows file-lock failures.

---

## 5. Commits and pull requests

1. **Commit messages**: clear Chinese summaries describing the core change.
2. **Secrets check**: never commit real API keys, tokens, private keys/certificates, or unredacted configs.
3. **Documentation sync**: core logic, command, or API changes must update relevant docs and `docs/skills/operate-axon/`.

---

## 6. Community and review

- **Bugs and ideas**: use the repository Issue templates. Search existing issues first and include version, affected entry point, and reproduction steps.
- **Security vulnerabilities**: do not open a public issue; use the private channel in [SECURITY.md](./SECURITY.md) (or [SECURITY.en.md](./SECURITY.en.md)).
- **Pull requests**: fill in the PR template with changes, impact, and verification evidence. PRs with failing gates do not enter review.
- **Review expectations**: focus on correctness, edge cases, cross-platform impact, and documentation consistency; authors resolve open items before merge.
- **Conduct**: all project spaces follow the [Code of Conduct](./CODE_OF_CONDUCT.en.md).

---

## 7. Branch model (trunk-based)

`master` is the only long-lived branch and must remain releasable at all times.

| Branch | Purpose | Lifetime |
|---|---|---|
| `master` | Sole integration branch, protected | Permanent |
| `feat/<slug>` | New features | Short-lived, ideally ≤ 5 days |
| `fix/<slug>` | Bug fixes | Short-lived |
| `chore/<slug>`, `docs/<slug>`, `deps/<slug>` | Maintenance, docs, dependency upgrades | Short-lived |

- All branches branch from `master`, merge back to `master`, and are deleted immediately after merge.
- `master` is protected: PRs require all three checks (`Check (ubuntu-latest)`, `Check (windows-latest)`, `Check (macos-latest)`) to pass.
- Administrator bypass is reserved for urgent build-definition fixes; routine changes go through PRs.
- Never force-push `master`; on rejection, `pull --rebase` and retry.

## 8. Commit message convention

With squash merges, the PR title becomes the final commit message:

```text
<type>(<scope>): <Chinese summary>

<Body: why, impact, verification>
```

- `type`: `feat`, `fix`, `refactor`, `perf`, `docs`, `test`, `build`, `ci`, `chore`, `revert`.
- `scope`: crate name or `ci`, `docs`, `deps`, e.g. `feat(desktop)`, `fix(agent-runtime)`.
- Summary ≤ 50 characters; no en/em dashes anywhere in the message.
- Breaking changes start the body with `BREAKING CHANGE:` and explain migration.

## 9. Release process

1. Semantic versioning; in 0.x, MINOR carries features and PATCH carries fixes.
2. Tag an annotated `vX.Y.Z` on `master`; `.github/workflows/release.yml` builds the release.
3. Tags are only accepted on `master`; tags on other branches do not publish.
4. Maintain `CHANGELOG.md` per Keep a Changelog, completing the version section before release.

## 10. Dependency upgrades

- Dependabot opens weekly PRs grouping patch and minor updates, with a cap of 3 open items per ecosystem.
- Major versions are not automated; maintainers open them explicitly with impact and three-platform results.
- Stable releases only: no `alpha`, `beta`, `rc`, `canary`, or `next`.
- PRs touching `Cargo.lock` must verify all three platform checks.
- Feature PRs must not bundle dependency upgrades.
