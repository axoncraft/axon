# CLI Reference

The CLI help output is the authoritative source for flags and available subcommands:

```bash
axon --help
axon <COMMAND> --help
```

## 1. Task interaction and execution

```bash
# Launch the full-screen terminal UI (TUI)
axon
axon "Explain the current workspace"

# Launch the cross-platform desktop workbench
axon desktop

# Run a single task non-interactively (scripts and automation)
axon run "Add error handling to the API"
axon run --format json "Diagnose why tests failed"

# Continue a task in the current workspace session
axon run --continue "Finish the previous task"

# Request stopping a running session
axon stop
axon stop --session <SESSION_ID>
```

Without a subcommand, positional arguments are executed as a personal-agent request in the interactive TUI. `axon run` gives explicit control over model, session, file attachments, tool allowlist, and structured output format (Text or JSON).

## 2. Configuration and environment setup

```bash
axon setup                             # Interactive setup wizard
axon setup voice --help                 # Voice configuration ([voice] section, read/write)
axon setup location --help              # Geolocation and Tencent signing key ([location] section)
axon config --help                     # Inspect configuration (get / set / validate / edit)
axon config validate                   # Validate current config.toml
axon providers                         # List configured provider status
axon models                            # List available models
axon auth --help                       # Manage authentication state and login
axon doctor                            # Full system health check
axon doctor --check runtime --fix      # Detect and auto-repair runtime environment
axon gateway --help                    # Gateway keys, QR pairing, tunneling, push (key / pair / tunnel / push)
axon gateway pair [--relay <URL>]      # Generate one-time mobile pairing QR code
axon gateway tunnel status             # Tunnel config, host fingerprint, live session stats
axon gateway push devices              # Redacted summary of registered push devices (--format text|json)
axon notify send --session <id> --title <t> --summary <s> [--status info|running|success|warning|error] [--icon <icon>] [--correlation-key <k>] [--wake | --passive] [--expires-in 1h] [--json]
axon notify list --session <id> [--limit 50] [--json]
axon notify dismiss --session <id> --notification <id> [--json]
```

`axon notify` lets scripts or external tools write task progress as notifications: by default display-only without creating a turn; `--wake` additionally triggers an independent turn. Notifications sharing a `--correlation-key` collapse into one entry on desktop and mobile, keeping the latest status. `setup` validates locally and writes configuration atomically; manual edits to `config.toml` or adjacent `.env` are reloaded automatically on the next command.

For voice providers and ASR/TTS model fields, see [Voice Capabilities](../voice.md) (中文). For mobile pairing, tunneling, and push, see [Axon Mobile](../mobile.md) (中文).

## 3. Extensions and tooling

```bash
axon mcp --help                        # Manage MCP servers (list / get / add / remove / login / logout)
axon skills                            # List loaded skills
axon skills --summary                  # Summarize loaded skills
axon lsp --help                        # LSP language services and code diagnostics
```

Tool calls are governed by the two-state `Allowed` / `Forbidden` execution permission, runtime safety boundaries, and an explicit `--tool` allowlist. Advanced capabilities such as image generation are provided on demand by Skills or connectors rather than top-level CLI subcommands.

## 4. Daemon and background service

```bash
# Service management (installer registers automatically; use these to repair)
axon daemon install
axon daemon uninstall
axon daemon start
axon daemon stop
axon daemon status                     # Quick install and run check
axon daemon restart

# Operations surface
axon daemon health                     # Internal health snapshot (leases, backlog, subscriptions)
axon daemon drain                      # Drain pending queues and stop safely
axon daemon run --root <AXON_ROOT> --config-path <CONFIG>
axon daemon attach <SESSION_ID>        # Reattach to a session event stream

# Standalone foreground HTTP gateway
axon serve --host 127.0.0.1 --port 3000
```

The daemon receives input, executes in workspace order, hosts scheduled jobs, maintains memory governance, and provides the local gateway. Background work continues to a terminal state after the client disconnects.

## 5. Automation, usage, and metrics

```bash
axon cron --help                       # Scheduled jobs (list / inspect / create / update / pause / resume / run / remove / tick / holiday)
axon cron create --name "Daily review" --schedule "0 9 * * *" --prompt "Review the repository" --wake session:<session-id>
                                       # --wake selects the session to wake after execution (session:<id>);
                                       # omit it to record the run without delivery
axon cron create --name "Work log" --schedule "workday:0 8-20 * * *" --prompt "Remind me to log hours"
                                       # Schedule fields support ranges 1-9, steps */5, range steps 9-18/2;
                                       # prefixes workday / holiday / weekend follow the Chinese calendar,
                                       # while weekday means Monday-Friday regardless of holidays
axon cron list --search review          # Fuzzy filter across job_id, name, schedule, prompt, skills, workdir, and script
axon cron list --status active          # Filter by status: active / paused / completed / removed
axon cron inspect <JOB_ID>              # Config detail, status, and the 10 most recent runs (adjust with --runs)
axon cron inspect review                # Fuzzy search: a unique match shows detail; multiple matches list candidates
axon cron tick --limit 20              # Manually advance a due scan; missed triggers during downtime are deferred, not backfilled
axon cron holiday sync                 # Fetch statutory holidays and adjusted workdays for current and next year
axon usage --period 7d                 # Token consumption and cost board for the last 7 days
axon usage audit                       # Audit log query
axon pricing --help                    # Model pricing rules and cost accounting
```

## 6. Maintenance and diagnostics

```bash
axon upgrade                           # Check and upgrade smoothly to the latest version
axon package                           # Build a portable release package
axon export --output <PATH>            # Export runtime data
axon completion bash                   # Generate shell completions (bash / zsh / fish / powershell)
axon exec <COMMAND...>                 # Execute a controlled local command

# Persona system: validate persona files and inspect persistent state
axon persona validate [--file <PATH>]  # Validate SOUL.md (or given file) against axon-soul/v1
axon persona status [--json]           # Show persona store, current state, recent transitions, learned styles
axon persona style list [--all]        # List learned styles
axon persona style retire <STYLE_ID>   # Retire a learned style
axon persona reset --yes               # Reset persona state to baseline without touching persona file or learned styles
```

Axon decides on its own whether to continue existing work and manages context per workspace. Session-level inspection, deletion, export, and repair go through `axon sessions`:

```bash
axon sessions list                     # List sessions with title, last activity, and turns
axon sessions list --all               # Include archived sessions
axon sessions resume <id>              # Set the default target for --continue
axon sessions reset <id>               # Keep the session and history, start a new runtime window
```

Persona fields, modes, and size budget: [Persona System](../persona.md) (中文); `axon doctor --check persona` applies the same validation.
