# Axon Documentation

**Read this in other languages:** [简体中文](../README.md)

Axon is a personal agent and tactical collaboration platform built in Rust — *Knowing Your Intent, Delivering Your Outcome*. It shares one set of sessions, memory, and skills across the desktop workbench, phone and tablet, full-screen terminal, and CLI, deepening its understanding with every interaction.

This index covers **product documentation**: what you can see, operate, and configure. Developer and maintainer documentation is linked at the end.

## Quick navigation

| Your goal | Start here |
| --- | --- |
| Understand what Axon is and what it does | [System Overview](./overview.md) → [Core Concepts](./concepts.md) |
| Install and complete your first task | [Quick Start](./quickstart.md) |
| Connect your own model provider | [Configuration](../configuration.md) (中文) → [Providers](../providers.md) (中文) |
| Work in the desktop app or terminal | [Desktop](../desktop.md) (中文) → [Terminal TUI](../tui.md) (中文) |
| Control the workbench from phone or tablet | [Axon Mobile](../mobile.md) (中文) |
| Extend tools, skills, and MCP | [Tool Contract](../tool-schema.md) (中文) → [Skills](../skills.md) (中文) → [MCP](../mcp.md) (中文) |
| Manage memory and long-term cognition | [Memory Management](../memory-management.md) (中文) |
| Tune persona and expression | [Persona System](../persona.md) (中文) |
| Background service, troubleshooting, security | [Daemon](../daemon.md) (中文) → [Troubleshooting](../troubleshooting.md) (中文) → [Security Baseline](../security-baseline.md) (中文) |
| Voice input and speech output | [Voice Capabilities](../voice.md) (中文) |
| Usage, cost, and pricing | [Usage](../usage.md) (中文) |

## 1. Available in English

- [System Overview](./overview.md) — product positioning, four forms, request lifecycle, and capability boundaries
- [Core Concepts](./concepts.md) — sessions, turns, interactions, background work, and workspaces
- [Quick Start](./quickstart.md) — installation, setup wizard, and first task
- [CLI Reference](./cli.md) — commands, arguments, and headless automation
- [Configuration templates](#6-examples-and-templates)

English translations of the remaining topics are in progress; the links above point to the authoritative Chinese versions.

## 2. Configuration and models (中文)

- [Configuration Reference](../configuration.md) — keys you can change in `config.toml`
- [Providers and Model Routing](../providers.md) — multi-provider setup, routing, and failover
- [Persona System](../persona.md) — persona format, mode inference, and expression tuning

## 3. Background service and security (中文)

- [Daemon](../daemon.md) — service management, external events, health checks, data retention, and upgrades
- [Security Baseline](../security-baseline.md) — connection modes, transport trust, credentials, and access boundaries
- [Troubleshooting](../troubleshooting.md) — symptoms, diagnostics, and actions

## 4. Extensions (中文)

- [MCP Integration](../mcp.md) — server registration, tool discovery, and OAuth authorization
- [Skill System](../skills.md) — skill structure, loading rules, and authoring
- [Built-in Tool Contract](../tool-schema.md) — tool parameters, results, and display contract

## 5. Memory and voice (中文)

- [Memory Management](../memory-management.md) — classification, admission, replacement, archiving, and self-healing
- [Voice Capabilities](../voice.md) — dual-brain voice, continuous conversation, provider protocols, state machine, and troubleshooting

## 6. Examples and templates

- [`config.example.toml`](../../config.example.toml) — fully commented configuration template for `$HOME/.axon/config.toml`
- [`.env.example`](../../.env.example) — environment variables and API key template
- [`mcp_stdio.example.json`](../../mcp_stdio.example.json) — MCP stdio server registration example
- [`mcp_streamable_http.example.json`](../../mcp_streamable_http.example.json) — MCP streamable HTTP server registration example
- [`installer/windows/README.md`](../../installer/windows/README.md) — Windows MSI build and installation notes
- [`homebrew/axon.rb`](../../homebrew/axon.rb) — Homebrew formula

## 7. Changelog and license

- [CHANGELOG](../../CHANGELOG.md) — release notes
- [Releases](https://github.com/axoncraft/axon/releases) — packages and release history
- [MIT License](../../LICENSE) — open-source license
- [Back to project home](../../README.en.md) — English README

## 8. Community and governance

- [Security Policy](../../SECURITY.en.md) — private vulnerability reporting
- [Code of Conduct](../../CODE_OF_CONDUCT.en.md) — community expectations
- [Contributing Guide](../../CONTRIBUTING.en.md) — development workflow and quality gates
- [Issue Tracker](https://github.com/axoncraft/axon/issues/new/choose) — structured bug and feature templates

## 9. Developer entry points

UI design specifications are developer documentation, not product documentation; see [Design System](../design/README.md) (中文). The repository-level implementation rules live in [AGENTS.md](../../AGENTS.md).

---

Run `axon --help` or `axon <COMMAND> --help` for authoritative command flags. Documentation changes must pass `python tools/check-docs.py` (links, terminology, and product-doc cleanliness).
